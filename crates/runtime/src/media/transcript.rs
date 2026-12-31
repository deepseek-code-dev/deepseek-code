//! Project only the selected WAV, and only to the account's configured voice
//! service. The provider never receives that audio on a text-only route.
use super::*;
use crate::services::{voice, EnvironmentCredentials};
use delivery::Part;

pub(super) const SETUP: &str = "Audio not sent: use dcl voice-config local or dcl voice-config URL for transcription, or enable Audio (/provider, Ctrl+O).";

pub(super) async fn fallback(dir: &Path, digest: &str, start: f64, end: f64) -> Part {
    let future = async {
        let Some((config, paths)) = turn::voice()? else {
            return Ok(Part::Notice(SETUP.into()));
        };
        cached(
            dir,
            digest,
            start,
            end,
            &config,
            &EnvironmentCredentials,
            &paths,
        )
        .await
        .map(Part::Text)
    };
    match tokio::time::timeout(std::time::Duration::from_secs(20), future).await {
        Ok(Ok(part)) => part,
        _ => Part::Notice("Audio transcription failed; check dcl voice-config and its credential or try a shorter range.".into()),
    }
}

pub(super) async fn cached(
    dir: &Path,
    digest: &str,
    start: f64,
    end: f64,
    config: &voice::VoiceConfig,
    credentials: &dyn crate::services::Credentials,
    paths: &crate::runtime::RuntimePaths,
) -> Result<String> {
    // The digest identifies the actual decoded samples, including after resume.
    // Scope by absolute range and settings too; never persist a credential.
    config.validate()?;
    let id = Sha256::digest(serde_json::to_vec(&(digest, start, end, config))?);
    let key = format!("transcript-v1-{id:x}.txt");
    let path = dir.join(&key);
    if fs::metadata(&path).is_ok_and(|m| m.len() <= 65536) {
        return Ok(tokio::fs::read_to_string(path).await?);
    }
    let wav = load_blob(dir, digest, 10 * 1024 * 1024).await?;
    let result = voice::request(config, credentials, wav, "audio/wav", true, paths).await?;
    let mut text = String::new();
    for s in result.segments {
        let from = start + s.start.max(0.);
        let to = (start + s.end).min(end);
        if to > from && !s.text.trim().is_empty() {
            text.push_str(&format!("[{from:.3}–{to:.3}s] {}\n", s.text.trim()));
        }
    }
    if text.is_empty() {
        text = format!("[{start:.3}–{end:.3}s] {}", result.text.trim());
    }
    let text = format!("Audio transcript:\n{text}");
    ensure!(text.len() <= 65536, "Transcript too long");
    save(dir, &key, text.as_bytes())?;
    Ok(text)
}
