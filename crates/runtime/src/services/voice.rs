use super::{validate_endpoint, ServiceContext};
use crate::db::session_store::GlobalSetting;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct VoiceConfig {
    /// Full OpenAI-compatible audio transcription URL, e.g. /v1/audio/transcriptions.
    pub endpoint: String,
    pub model: String,
    pub credential: String,
    pub language: Option<String>,
}
impl VoiceConfig {
    pub fn validate(&self) -> Result<()> {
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
    let result = request(&config, context.credentials.as_ref(), bytes, mime, false).await?;
    Ok(result.text)
}

#[derive(Deserialize)]
pub(crate) struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Deserialize)]
pub(crate) struct Transcript {
    pub text: String,
    #[serde(default)]
    pub segments: Vec<Segment>,
}

pub(crate) async fn request(
    config: &VoiceConfig,
    credentials: &dyn super::Credentials,
    bytes: Vec<u8>,
    mime: &str,
    timed: bool,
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
