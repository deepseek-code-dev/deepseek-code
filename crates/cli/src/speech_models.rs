//! Which of OpenAI's models recognize and make speech in calls.
use anyhow::{ensure, Context, Result};
use deepseek_code_core::{runtime::RuntimePaths, services::shell_settings};
use deepseek_code_speech_services::{Hints, Models, SpeechService, OPENAI_VOICES};
use futures::StreamExt;

const KEY: &str = "speechModels";

/// Asked for every request, so a change needs no restart.
pub fn load(paths: &RuntimePaths) -> Models {
    let saved = shell_settings::document(&paths.data_dir).ok();
    saved
        .and_then(|value| serde_json::from_value(value.get(KEY)?.clone()).ok())
        .unwrap_or_default()
}

fn save(paths: &RuntimePaths, models: &Models) -> Result<()> {
    let mut value = shell_settings::document(&paths.data_dir)?;
    value[KEY] = serde_json::to_value(models)?;
    shell_settings::save_document(&paths.data_dir, &value)
}

pub async fn run(
    paths: &RuntimePaths,
    recognition: Option<&str>,
    voice: Option<&str>,
    reset: bool,
) -> Result<()> {
    let models = change(load(paths), recognition, voice, reset)?;
    if reset {
        save(paths, &models)?;
    } else if recognition.is_some() || voice.is_some() {
        let tried = models.clone();
        let service = crate::im_commands::openai(paths).with_models(move || tried.clone());
        ensure!(
            service.ready(),
            "Add an enabled provider for api.openai.com with an API key first."
        );
        try_out(&service, recognition.is_some(), voice.is_some()).await?;
        save(paths, &models)?;
    }
    println!("OpenAI's models in calls\n  recognition: {}\n  voice: {}", models.recognition, models.voice);
    println!("They are used where OpenAI is chosen: dcl im voice, dcl phone voice NUMBER.");
    Ok(())
}

fn change(saved: Models, recognition: Option<&str>, voice: Option<&str>, reset: bool) -> Result<Models> {
    let mut models = if reset { Models::default() } else { saved };
    for (model, slot) in [(recognition, &mut models.recognition), (voice, &mut models.voice)] {
        if let Some(model) = model.map(str::trim) {
            ensure!(
                !model.is_empty() && model.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b)),
                "Not a model ID: {model:?}"
            );
            *slot = model.to_owned();
        }
    }
    ensure!(
        !models.voice.contains("tts"),
        "{} cannot be used: OpenAI shuts its text-to-speech models down on 2027-01-06. Choose a realtime model, such as {}.",
        models.voice,
        Models::default().voice
    );
    Ok(models)
}

/// A call must not be the first to find out that a model does not fit.
async fn try_out(service: &dyn SpeechService, recognition: bool, voice: bool) -> Result<()> {
    if recognition {
        let quiet = vec![0; 16_000];
        let result = service.recognize(&quiet, &Hints::default()).await;
        result.context("OpenAI does not recognize speech with this model; nothing was changed")?;
    }
    if voice {
        let result = async {
            let mut parts = service.speak("Hello.", OPENAI_VOICES[0]).await?;
            let mut samples = 0;
            while let Some(part) = parts.next().await {
                samples += part?.len();
            }
            ensure!(samples > 0, "no speech arrived");
            anyhow::Ok(())
        };
        result.await.context("OpenAI does not speak with this model; nothing was changed")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn models_are_saved_only_when_they_can_be_tried() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let preset = Models::default();
        assert_eq!(load(&paths), preset);
        // There is no key to try it with.
        let refused = run(&paths, Some("whisper-1"), None, false).await;
        assert!(refused.unwrap_err().to_string().contains("API key"));
        assert_eq!(load(&paths), preset);

        let other = change(preset.clone(), Some("whisper-1"), None, false).unwrap();
        save(&paths, &other).unwrap();
        assert_eq!(load(&paths).recognition, "whisper-1");
        assert_eq!(load(&paths).voice, preset.voice);
        run(&paths, None, None, true).await.unwrap();
        assert_eq!(load(&paths), preset);

        for bad in ["", "a b", "x?y=1"] {
            assert!(change(preset.clone(), Some(bad), None, false).is_err(), "{bad}");
        }
        let tts = change(preset, None, Some("gpt-4o-mini-tts"), false).unwrap_err();
        assert!(tts.to_string().contains("2027-01-06"));
    }
}
