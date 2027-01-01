use super::{validate_endpoint, ServiceContext};
use crate::db::session_store::GlobalSetting;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;

use deepseek_code_asr::{Engine, Transcript};
pub use deepseek_code_asr::{download_mb, MODEL, QWEN, TINYASR};

pub const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct VoiceConfig {
    /// `local` or a full OpenAI-compatible audio transcription URL.
    pub endpoint: String,
    pub model: String,
    pub credential: String,
    pub language: Option<String>,
}
impl VoiceConfig {
    pub fn local(model: &str, language: Option<String>) -> Result<Self> {
        let config = Self {
            endpoint: "local".into(),
            model: if model == "whisper" { MODEL } else { model }.into(),
            credential: String::new(),
            language,
        };
        config.validate()?;
        Ok(config)
    }

    /// Called only by explicit local setup, before saving the new preference.
    pub async fn install(&self, paths: &crate::runtime::RuntimePaths) -> Result<()> {
        ensure!(self.is_local(), "Only local voice models can be installed");
        self.validate()?;
        Engine::from_model(&self.model)?
            .install(&paths.layout().resources_dir("voice"))
            .await
    }

    pub fn is_local(&self) -> bool {
        self.endpoint == "local"
    }

    pub fn prepare(&self, credentials: &dyn super::Credentials) -> Result<()> {
        self.validate()?;
        if !self.is_local() {
            credentials.get(&self.credential)?;
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if self.is_local() {
            Engine::from_model(&self.model)?;
            ensure!(
                matches!(self.language.as_deref(), None | Some("auto" | "zh" | "en")),
                "Local voice language must be auto, zh or en"
            );
            return Ok(());
        }
        validate_endpoint(&self.endpoint)?;
        ensure!(
            !self.model.trim().is_empty() && !self.credential.trim().is_empty(),
            "Model and credential name are required"
        );
        Ok(())
    }
}

/// The language chosen for local recognition, which calls follow too.
pub fn local_language(db: &impl crate::db::session_store::GlobalPreferences) -> Option<String> {
    let config: Option<VoiceConfig> = db
        .global_preference(GlobalSetting::MachinePreference("voice"))
        .ok()
        .flatten();
    config.filter(VoiceConfig::is_local)?.language
}

pub async fn transcribe(
    context: &ServiceContext<impl crate::db::session_store::GlobalPreferences>,
    bytes: Vec<u8>,
    mime: &str,
) -> Result<String> {
    let config: VoiceConfig = context
        .global_setting(GlobalSetting::MachinePreference("voice"))?
        .context("Voice backend is not configured; configure an audio transcription endpoint")?;
    transcribe_with(context, &config, bytes, mime).await
}

/// Use the backend chosen before recording, even if preferences change mid-turn.
pub async fn transcribe_with<D>(
    context: &ServiceContext<D>,
    config: &VoiceConfig,
    bytes: Vec<u8>,
    mime: &str,
) -> Result<String> {
    let result = request(
        config,
        context.credentials.as_ref(),
        bytes,
        mime,
        false,
        &context.paths,
    )
    .await?;
    Ok(result.text)
}

pub(crate) async fn request(
    config: &VoiceConfig,
    credentials: &dyn super::Credentials,
    bytes: Vec<u8>,
    mime: &str,
    timed: bool,
    paths: &crate::runtime::RuntimePaths,
) -> Result<Transcript> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_AUDIO_BYTES,
        "Audio must contain 1..25 MiB"
    );
    let extension = match mime {
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/webm" => "webm",
        "audio/ogg" => "ogg",
        "audio/mp4" => "mp4",
        "audio/mpeg" => "mp3",
        _ => anyhow::bail!("Unsupported audio format: {mime}"),
    };
    config.validate()?;
    if config.is_local() {
        ensure!(extension == "wav", "Local voice requires PCM WAV audio");
        return Engine::from_model(&config.model)?
            .recognize(
                &paths.layout().resources_dir("voice"),
                bytes,
                config.language.as_deref(),
            )
            .await;
    }
    let token = credentials.get(&config.credential)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let build = |bytes, format: &'static str| -> Result<_> {
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(format!("recording.{extension}"))
            .mime_str(mime)?;
        let mut form = reqwest::multipart::Form::new()
            .part("file", part)
            .text("model", config.model.clone())
            .text("response_format", format);
        if let Some(language) = config.language.as_ref().filter(|s| !s.is_empty()) {
            form = form.text("language", language.clone());
        }
        Ok(client
            .post(&config.endpoint)
            .bearer_auth(&token)
            .multipart(form))
    };
    let mut response = if timed {
        let response = crate::foreground::send(build(bytes.clone(), "verbose_json")?).await?;
        // Some compatible transcription models only implement plain JSON.
        if matches!(response.status().as_u16(), 400 | 422) {
            crate::foreground::send(build(bytes, "json")?).await?
        } else {
            response
        }
    } else {
        crate::foreground::send(build(bytes, "json")?)
            .await
            .context("Audio transcription connection failed")?
    };
    ensure!(
        response.status().is_success(),
        "Audio transcription returned HTTP {}",
        response.status()
    );
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            body.len() + chunk.len() <= 1024 * 1024,
            "Transcription response too large"
        );
        body.extend_from_slice(&chunk);
    }
    let result: Transcript =
        serde_json::from_slice(&body).context("Invalid audio transcription response")?;
    ensure!(!result.text.trim().is_empty(), "No speech was recognized");
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_setup_ignores_credentials_and_rejects_untrusted_models() {
        struct NoSecrets;
        impl crate::services::Credentials for NoSecrets {
            fn get(&self, _: &str) -> Result<String> {
                panic!("local voice cannot use credentials")
            }
        }
        let mut config = VoiceConfig {
            endpoint: "local".into(),
            model: MODEL.into(),
            credential: String::new(),
            language: None,
        };
        for model in [MODEL, TINYASR] {
            config.model = model.into();
            for lang in ["auto", "zh", "en"] {
                config.language = Some(lang.into());
                config.prepare(&NoSecrets).unwrap();
            }
        }
        config.language = Some("bad".into());
        assert!(config.validate().is_err());
        config.language = None;
        config.model = "../untrusted".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn old_whisper_and_remote_preferences_keep_their_meaning() {
        let old: VoiceConfig = serde_json::from_str(
            r#"{"endpoint":"local","model":"ggml-small-q5_1.bin","credential":""}"#,
        )
        .unwrap();
        old.validate().unwrap();
        assert_eq!(Engine::from_model(&old.model).unwrap(), Engine::Whisper);
        assert_eq!(
            VoiceConfig::local("whisper", None).unwrap().model,
            old.model
        );
        let remote = VoiceConfig {
            endpoint: "https://example.com/v1/audio/transcriptions".into(),
            model: TINYASR.into(),
            credential: "VOICE_API_KEY".into(),
            language: Some("fr".into()),
        };
        assert!(!remote.is_local());
        remote.validate().unwrap();
        assert!(VoiceConfig::local(TINYASR, Some("fr".into())).is_err());
    }
}
