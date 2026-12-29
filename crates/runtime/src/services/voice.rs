use super::{validate_endpoint, ServiceContext};
use crate::db::session_store::GlobalSetting;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;

use deepseek_code_asr::Transcript;
pub use deepseek_code_asr::MODEL;

pub async fn install(paths: &crate::runtime::RuntimePaths) -> Result<()> {
    deepseek_code_asr::install(&paths.layout().resources_dir("voice")).await
}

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
            ensure!(self.model == MODEL, "Unsupported local speech model");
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
        Some(&context.paths),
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
    paths: Option<&crate::runtime::RuntimePaths>,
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
        let fallback;
        let paths = match paths {
            Some(paths) => paths,
            None => {
                fallback =
                    crate::runtime::RuntimePaths::new(crate::runtime::resolve_default_data_dir()?)?;
                &fallback
            }
        };
        return deepseek_code_asr::recognize(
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
        for lang in ["auto", "zh", "en"] {
            config.language = Some(lang.into());
            config.prepare(&NoSecrets).unwrap();
        }
        config.language = Some("bad".into());
        assert!(config.validate().is_err());
        config.language = None;
        config.model = "../untrusted".into();
        assert!(config.validate().is_err());
    }
}
