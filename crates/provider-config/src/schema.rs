use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// What a model can accept when prior Responses reasoning is replayed.
///
/// The value is inferred from the model name unless the saved provider
/// configuration sets `reasoning_replay` explicitly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningReplay {
    /// Never replay reasoning.
    None,
    /// Replay only items issued by the same provider and model, verbatim.
    Encrypted,
    /// Same-issuer items verbatim; foreign items as plaintext only.
    #[default]
    Plaintext,
    /// Emits encrypted and plaintext items; also accepts foreign plaintext.
    Both,
}

impl ReasoningReplay {
    /// OpenAI's closed models return encrypted reasoning plus a plaintext
    /// summary; most other Responses endpoints return plaintext only.
    pub fn infer(model_id: &str) -> Self {
        let name = model_id.rsplit("::").next().unwrap_or(model_id);
        let name = name.split('[').next().unwrap_or(name).to_ascii_lowercase();
        const BOTH_PREFIXES: &[&str] = &[
            "gpt-4.1", "gpt-4o", "gpt-5", "gpt-6", "o1", "o3", "o4", "codex", "chatgpt",
        ];
        if BOTH_PREFIXES.iter().any(|prefix| name.starts_with(prefix)) {
            Self::Both
        } else {
            Self::Plaintext
        }
    }

    pub fn allows_foreign_plaintext(self) -> bool {
        matches!(self, Self::Plaintext | Self::Both)
    }
}

/// Logical effort name to protocol value. A null value marks an unsupported level.
pub type ThinkingLevelMap = std::collections::BTreeMap<String, Option<String>>;

pub const EFFORT_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
pub const INPUT_TYPES: [&str; 5] = ["text", "image", "pdf", "audio", "video"];

pub fn declared_effort(map: &ThinkingLevelMap, level: &str) -> Option<String> {
    let value = map.get(level)?.as_deref()?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_input: Option<Vec<String>>,
    /// `preserve` (default) sends the image; `ocr_text` sends local OCR text.
    /// Unknown or absent values follow the known model capability.
    #[serde(default)]
    pub image_mode: Option<String>,
    #[serde(default)]
    pub pdf_text_only: bool,
    #[serde(default)]
    pub api: Option<String>,
    pub supports_tools: bool,
    pub supports_streaming: bool,
    pub context_window: Option<u32>,
    pub cost_per_1k_input: Option<f64>,
    pub cost_per_1k_output: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    #[serde(
        default,
        rename = "thinkingLevelMap",
        alias = "thinking_level_map",
        skip_serializing_if = "Option::is_none"
    )]
    pub thinking_level_map: Option<ThinkingLevelMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_replay: Option<ReasoningReplay>,
}

impl ModelConfig {
    /// Resolve a saved preference without loading the full runtime's builtin catalog.
    pub fn wire_effort(&self, requested: Option<&str>) -> Option<String> {
        if self.reasoning == Some(false) {
            return None;
        }
        let requested = requested?;
        let index = EFFORT_LEVELS.iter().position(|&level| level == requested)?;
        if let Some(map) = &self.thinking_level_map {
            return EFFORT_LEVELS
                .iter()
                .enumerate()
                .filter_map(|(i, level)| Some((i.abs_diff(index), declared_effort(map, level)?)))
                .min_by_key(|(distance, _)| *distance)
                .map(|(_, value)| value);
        }
        Some(
            match requested {
                "off" | "minimal" => "none",
                other => other,
            }
            .to_owned(),
        )
    }

    /// A saved map is a complete override. A refresh must not add levels or
    /// disable it just because the endpoint returned a different declaration.
    pub fn merge_reasoning(&mut self, reasoning: Option<bool>, levels: Option<&ThinkingLevelMap>) {
        if self.thinking_level_map.is_none() && self.reasoning != Some(false) {
            self.reasoning = self.reasoning.or(reasoning);
            self.thinking_level_map = levels.cloned();
        }
    }

    /// Explicit configuration wins; otherwise the model family decides.
    pub fn reasoning_replay(&self) -> ReasoningReplay {
        self.reasoning_replay
            .unwrap_or_else(|| ReasoningReplay::infer(&self.id))
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub provider_type: String,
    pub api_key: Option<String>,
    pub base_url: String,
    pub models: Vec<ModelConfig>,
    pub enabled: bool,
    pub is_default: bool,
    pub settings: HashMap<String, serde_json::Value>,
    pub supports_web_search: bool,
    pub web_search_strategy: Option<String>,
    pub web_search_tested_at: Option<u64>,
    pub web_search_test_reason: Option<String>,
}

pub fn credential_env(id: &str) -> String {
    match id {
        "google" => "GEMINI_API_KEY".to_string(),
        "google-vertex" => "GOOGLE_CLOUD_API_KEY".to_string(),
        "amazon-bedrock" => "AWS_BEARER_TOKEN_BEDROCK".to_string(),
        "zai" | "zai-coding-cn" => "ZAI_API_KEY".to_string(),
        "moonshotai" | "moonshotai-cn" => "MOONSHOT_API_KEY".to_string(),
        "minimax-cn" => "MINIMAX_CN_API_KEY".to_string(),
        "kimi-coding" => "KIMI_API_KEY".to_string(),
        "huggingface" => "HF_TOKEN".to_string(),
        "opencode-go" => "OPENCODE_API_KEY".to_string(),
        "vercel-ai-gateway" => "AI_GATEWAY_API_KEY".to_string(),
        "cloudflare-ai-gateway" | "cloudflare-workers-ai" => "CLOUDFLARE_API_KEY".to_string(),
        "qwen-token-plan-cn" | "qwen-token-plan-individual" => {
            "QWEN_TOKEN_PLAN_API_KEY".to_string()
        }
        "github-copilot" => "COPILOT_GITHUB_TOKEN".to_string(),
        "azure-openai-responses" => "AZURE_OPENAI_API_KEY".to_string(),
        "openai-codex" => "OPENAI_CODEX_TOKEN".to_string(),
        _ => format!("{}_API_KEY", id.replace('-', "_").to_uppercase()),
    }
}
