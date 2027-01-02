//! `/voice`: talking to the session of this terminal. What is heard goes the way
//! of `dcl sessions send`, so it also reaches a turn that is running.
use crate::session::Session;
use anyhow::{anyhow, bail, ensure, Result};
use deepseek_code_core::{
    db::session_store::settings::VOICE_CONVERSATION,
    runtime::RuntimePaths,
    services::{
        input_queue::{QueueMode, QueueOrigin},
        shell_settings,
    },
};
use deepseek_code_im::calls::VoiceEngine;
use deepseek_code_speech_services::SpeechService;
use deepseek_code_talk::{Event, Mouth, Talk};
use std::sync::{mpsc::Sender, Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

type Db = Arc<deepseek_code_core::db::session_store::Stores>;
type Service = Arc<dyn SpeechService>;
/// The voice chosen last, in settings.json.
const KEY: &str = "terminalVoice";

struct On {
    talk: Talk,
    db: Db,
    session: Arc<Mutex<String>>,
}

static ON: Mutex<Option<On>> = Mutex::new(None);
static HEARD: Notify = Notify::const_new();

fn on() -> MutexGuard<'static, Option<On>> {
    ON.lock().unwrap_or_else(|e| e.into_inner())
}

fn mouth(act: impl FnOnce(&Mouth)) {
    let mouth = on().as_ref().map(|on| on.talk.mouth.clone());
    if let Some(mouth) = mouth {
        act(&mouth);
    }
}

pub fn is_on() -> bool {
    on().is_some()
}

/// Reads aloud what the terminal shows of an answer.
pub fn text(delta: &str) {
    mouth(|m| m.text(delta));
}

/// Where the answers of a turn begin and end.
pub fn event(event: &serde_json::Value) {
    match event["type"].as_str().unwrap_or_default() {
        "tool_start" => mouth(Mouth::pause),
        // A question that was asked meanwhile reached the model, or the turn is over.
        "queued_input" | "result" => mouth(Mouth::next),
        _ => (),
    }
}

/// Esc also ends what is being read aloud.
pub fn interrupt() {
    mouth(|m| {
        m.interrupt();
        m.next();
    });
}

/// Returns when something was said, which waits in the session's queue.
pub async fn heard() {
    HEARD.notified().await;
}

fn tell_model(db: &Db, session: &str, talking: bool) -> Result<()> {
    let session = db.open_session(session)?;
    if session
        .read(|r| r.setting(VOICE_CONVERSATION))?
        .unwrap_or(false)
        != talking
    {
        session.write(|w| w.set_setting(VOICE_CONVERSATION, &talking))?;
    }
    Ok(())
}

/// The conversation goes on in the session that this terminal changed to. One
/// that was left behind by a crash ends.
pub fn follow(session: &Session) -> Result<()> {
    static SEEN: Mutex<String> = Mutex::new(String::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if *seen == session.id {
        return Ok(());
    }
    let talking = match &*on() {
        Some(on) => {
            let mut current = on.session.lock().unwrap_or_else(|e| e.into_inner());
            if *current != session.id {
                let _ = tell_model(&on.db, &current, false);
                current.clone_from(&session.id);
            }
            true
        }
        None => false,
    };
    tell_model(&session.store.db, &session.id, talking)?;
    seen.clone_from(&session.id);
    Ok(())
}

pub fn stop() -> &'static str {
    let Some(on) = on().take() else {
        return "Voice is not on. /voice turns it on.";
    };
    let session = on.session.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let _ = tell_model(&on.db, &session, false);
    "Voice is off."
}

/// Releases the microphone with the terminal.
pub struct Guard;

impl Drop for Guard {
    fn drop(&mut self) {
        if is_on() {
            stop();
        }
    }
}

/// The service whose voice this is, or the first one with a key.
fn choose(
    services: &[Service],
    wanted: Option<&str>,
    saved: Option<&str>,
) -> Result<(Service, String)> {
    let by_voice = |voice: &str| {
        services
            .iter()
            .find(|s| s.voices().contains(&voice))
            .cloned()
    };
    if let Some(voice) = wanted {
        let Some(service) = by_voice(voice) else {
            let names: Vec<_> = services.iter().flat_map(|s| s.voices()).copied().collect();
            bail!(
                "There is no voice {voice:?}. Choose one of: {}",
                names.join(", ")
            );
        };
        ensure!(
            service.ready(),
            "{} needs an enabled provider for its own API with an API key. Add one with /provider.",
            service.name()
        );
        return Ok((service, voice.to_owned()));
    }
    if let Some(voice) = saved {
        if let Some(service) = by_voice(voice).filter(|s| s.ready()) {
            return Ok((service, voice.to_owned()));
        }
    }
    let service = services.iter().find(|s| s.ready()).cloned().ok_or_else(|| {
        anyhow!("Voice needs an enabled provider for api.openai.com or api.deepseek.com with an API key. Add one with /provider.")
    })?;
    let voice = if service.voices().contains(&"marin") {
        "marin"
    } else {
        service.voices()[0]
    };
    Ok((service, voice.to_owned()))
}

/// Handles the argument of `/voice`; `notices` shows what happens later.
pub async fn command(
    argument: &str,
    paths: &RuntimePaths,
    session: &Session,
    notices: Sender<String>,
) -> Result<String> {
    let argument = argument.trim();
    let voice = match argument {
        "off" | "stop" => return Ok(stop().into()),
        "" if is_on() => return Ok(stop().into()),
        "" | "on" => None,
        voice => Some(voice),
    };
    let mut settings = shell_settings::document(&paths.data_dir)?;
    let mut services: Vec<_> = crate::im_commands::speech_services(paths)
        .map(|(_, s)| s)
        .into();
    services.reverse();
    let (service, name) = choose(&services, voice, settings[KEY].as_str())?;
    if let Some(voice) = voice {
        settings[KEY] = voice.into();
        shell_settings::save_document(&paths.data_dir, &settings)?;
    }
    if is_on() {
        stop();
    }
    let models = paths.layout().resources_dir("voice");
    let local = deepseek_code_phone::speech::Local::new(models);
    let voices = deepseek_code_phone::online::Voices::new(local, services);
    let voice = voices.open(&name, 1.0).await.map_err(|e| anyhow!("{e}"))?;
    let (talk, mut events) = Talk::start(service.clone(), voice).await?;
    let db = session.store.db.clone();
    let current = Arc::new(Mutex::new(session.id.clone()));
    tell_model(&db, &session.id, true)?;
    *on() = Some(On {
        talk,
        db: db.clone(),
        session: current.clone(),
    });
    tokio::spawn(async move {
        let mut last = String::new();
        while let Some(event) = events.recv().await {
            let notice = match event {
                Event::Heard(text) => {
                    let id = current.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    match submit(&db, &id, &text) {
                        Ok(()) => {
                            HEARD.notify_one();
                            continue;
                        }
                        Err(e) => format!("Voice: not sent: {text} ({e:#})"),
                    }
                }
                Event::Problem(text) => text,
                Event::Stopped(text) => {
                    stop();
                    text
                }
            };
            if notice != last {
                let _ = notices.send(notice.clone());
            }
            last = notice;
        }
    });
    let company = service.name();
    Ok(format!(
        "Voice is on: {name}. Speak whenever you like, also while dcl works or to interrupt an answer. \
         What you say and the answers go to {company}. Approvals still need the keyboard. /voice turns it off."
    ))
}

fn submit(db: &Db, session: &str, text: &str) -> Result<()> {
    // Speech is never a command.
    let text = text.trim_start_matches(['/', '!', '#', ' ']);
    if !text.is_empty() {
        db.open_session(session)?.enqueue(
            &format!("voice:{}", uuid::Uuid::new_v4()),
            &text.into(),
            QueueMode::Steer,
            QueueOrigin::User,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepseek_code_speech_services::{DeepSeek, OpenAi};

    fn services(openai: bool, deepseek: bool) -> [Service; 2] {
        let key = |ready: bool| move || ready.then(|| "key".to_owned());
        [
            Arc::new(OpenAi::new(key(openai))),
            Arc::new(DeepSeek::new(key(deepseek))),
        ]
    }

    #[test]
    fn a_voice_brings_its_service() {
        let chosen = |services: &[Service], wanted, saved| {
            choose(services, wanted, saved)
                .map(|(s, voice)| (s.name(), voice))
                .map_err(|e| e.to_string())
        };
        let both = services(true, true);
        assert_eq!(
            chosen(&both, None, None).unwrap(),
            ("OpenAI", "marin".into())
        );
        assert_eq!(
            chosen(&both, None, Some("tide")).unwrap(),
            ("DeepSeek", "tide".into())
        );
        assert_eq!(
            chosen(&both, Some("cedar"), Some("tide")).unwrap(),
            ("OpenAI", "cedar".into())
        );
        assert!(chosen(&both, Some("serena"), None)
            .unwrap_err()
            .contains("stella"));
        // The saved voice lost its key.
        let one = services(false, true);
        assert_eq!(
            chosen(&one, None, Some("marin")).unwrap(),
            ("DeepSeek", "stella".into())
        );
        assert!(chosen(&one, Some("marin"), None)
            .unwrap_err()
            .contains("OpenAI needs"));
        assert!(chosen(&services(false, false), None, None)
            .unwrap_err()
            .contains("api.openai.com"));
    }
}
