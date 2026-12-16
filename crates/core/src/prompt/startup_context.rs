//! Read the frozen session inputs for trajectory inspection. Never collect a fresh
//! Git status, read today's MEMORY.md, or append synthetic rows to the transcript.
use super::{first_message_reminders, frozen_reminder, session_origin_reminder, SessionReminders};
use crate::db::session_store::{settings::SESSION_ORIGIN, SessionDb};
use crate::services::{git_snapshot, memory_files::prompt};
use crate::session_files::{environment_file, is_safe_session, KNOWLEDGE_BLOCK};
use anyhow::Result;
use serde::Serialize;
use std::fs;

pub(crate) const GREETING: &str = "Hi! How can I help you?";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupContext {
    first_user: String,
    first_assistant: &'static str,
    second_user_prefix: String,
}

/// This is a reconstruction, not a provider payload. In particular, optional
/// reminders may have expired independently of the conversation.
pub fn cached(shard: &SessionDb) -> Result<Option<StartupContext>> {
    let id = shard.id();
    if !is_safe_session(id) {
        return Ok(None);
    }
    let stores = shard.scoped_stores();
    let root = stores.data_dir();
    let path = |suffix| environment_file(root, id, suffix);
    let Ok(environment) = fs::read_to_string(path(".txt")) else {
        return Ok(None);
    };
    if environment.is_empty() {
        return Ok(None);
    }
    let project = prompt::project_index(shard).ok().flatten();
    let (resident_indexes, profile_memory, origin) = shard.read(|r| {
        Ok((
            prompt::visible_indexes(r, None, &[], project.as_deref())?,
            r.setting(prompt::PROFILE)?,
            r.setting(SESSION_ORIGIN)?,
        ))
    })?;
    let frozen = |suffix| frozen_reminder(&path(suffix)).flatten();
    let first = first_message_reminders(SessionReminders {
        experience: frozen(".experience.json"),
        knowledge: frozen(KNOWLEDGE_BLOCK),
        loadable_tools: frozen(".loadable-tools.json"),
        available_skills: frozen(".skills.json"),
        inline_skills: frozen(".inline-skills.json"),
        environment: Some(environment),
        date: fs::read_to_string(path(".date.txt")).ok(),
        session_origin: origin.as_ref().and_then(session_origin_reminder),
        ..Default::default()
    });
    let git = fs::read_to_string(root.join("cache/git-status").join(format!("{id}.txt")))
        .ok()
        .filter(|text| !text.is_empty());
    let prefix = first_message_reminders(SessionReminders {
        resident_indexes,
        profile_memory,
        git: git.as_deref().map(git_snapshot::reminder),
        ..Default::default()
    });
    Ok(Some(StartupContext {
        first_user: first.join("\n\n"),
        first_assistant: GREETING,
        second_user_prefix: prefix.join("\n\n"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_inspection_uses_only_frozen_inputs_and_keeps_an_empty_git_snapshot_empty(
    ) -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = crate::runtime::RuntimePaths::new(tmp.path().into())?;
        let shard = paths.open_stores()?.create("inspect", Default::default())?;
        assert!(cached(&shard)?.is_none());
        let env = environment_file(tmp.path(), "inspect", ".txt");
        fs::create_dir_all(env.parent().unwrap())?;
        fs::write(&env, "frozen environment")?;
        let git = tmp.path().join("cache/git-status/inspect.txt");
        fs::create_dir_all(git.parent().unwrap())?;
        fs::write(&git, "")?;
        shard.write(|w| {
            w.set_setting(
                prompt::PROFILE,
                &"<system-reminder>frozen profile</system-reminder>".to_owned(),
            )
        })?;
        let cached_inputs = cached(&shard)?.unwrap();
        assert!(cached_inputs.first_user.contains("frozen environment"));
        assert_eq!(cached_inputs.first_assistant, GREETING);
        assert!(cached_inputs.second_user_prefix.contains("frozen profile"));
        assert!(!cached_inputs.second_user_prefix.contains("gitStatus"));
        fs::write(git, "# gitStatus\nold branch")?;
        let prefix = cached(&shard)?.unwrap().second_user_prefix;
        assert!(prefix.find("frozen profile").unwrap() < prefix.find("old branch").unwrap());
        assert!(shard.read(|r| r.messages())?.is_empty());
        Ok(())
    }
}
