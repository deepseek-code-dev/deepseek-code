//! A model-requested CLI restart, queued and executed by the interactive host
//! once the current turn finishes (equivalent to the user running `/restart`).
use crate::{db::session_store::settings, tools::ToolDefinition};
use anyhow::{ensure, Result};
use serde_json::json;

// Existing pending requests are stored as a plain reason string.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Request {
    Wait(String),
    Continue {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal_id: Option<String>,
    },
}

pub fn definition() -> ToolDefinition {
    ToolDefinition {
        summary: Some("Restart the interactive dcl CLI after the current turn finishes".into()),
        name: "Restart".into(),
        description: "Queue a restart of the interactive `dcl` process after the current turn finishes, resuming this same session (equivalent to `/restart`). By default the restored session waits for input; set auto_continue to run `/continue` once after restart. Useful after building and installing a new `dcl` binary so the running CLI picks up the updated executable. It does not interrupt the current turn; finish your response normally and the host will relaunch `dcl` immediately afterward. Only available in an interactive main CLI session.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "auto_continue": {
                    "type": "boolean",
                    "default": false,
                    "description": "Automatically continue unfinished work in the restored session."
                },
                "reason": {
                    "type": "string",
                    "maxLength": 500,
                    "description": "Optional short reason for restarting dcl."
                }
            },
            "additionalProperties": false
        }),
    }
}

pub fn request(
    db: &impl crate::db::session_store::SessionAccess,
    session: &str,
    reason: Option<&str>,
    auto_continue: bool,
) -> Result<String> {
    let note = reason.map(str::trim).unwrap_or("");
    ensure!(
        note.chars().count() <= 500,
        "reason must contain at most 500 characters"
    );
    let stored = if auto_continue {
        Request::Continue {
            reason: note.to_owned(),
            // A paused goal does not drive this turn, and must not stop the
            // unfinished work from continuing.
            goal_id: super::session_goals::active(db, session)?
                .filter(|goal| goal.state == "active")
                .map(|goal| goal.id),
        }
    } else {
        Request::Wait(note.to_owned())
    };
    db.select_session(session)?
        .set_preference(settings::RESTART_REQUEST, Some(&stored))?;
    let action = if auto_continue {
        "automatically continue unfinished work"
    } else {
        "wait for input"
    };
    Ok(format!("Restart queued. Once this turn finishes, dcl will restore this session and {action}. Complete your response normally."))
}

pub fn take(
    db: &impl crate::db::session_store::SessionAccess,
    session: &str,
) -> Result<Option<Request>> {
    db.select_session(session)?
        .take_preference(settings::RESTART_REQUEST)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{RuntimePaths, SessionStore};
    use crate::services::customization::{default_loading, is_core_tool, ToolLoading};

    #[test]
    fn restart_tool_is_on_demand_and_roundtrips_request() {
        assert!(!is_core_tool("Restart"));
        assert_eq!(
            default_loading("Restart"),
            ToolLoading {
                enabled: false,
                on_demand: true,
            }
        );
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let stores = paths.open_database().unwrap();
        let session_store = SessionStore::new(stores.clone());
        let id = session_store
            .create(&workspace, "test-model", "test-provider")
            .unwrap();

        assert_eq!(take(&*stores, &id).unwrap(), None);
        let msg = request(&*stores, &id, Some("installed updated dcl"), false).unwrap();
        assert!(msg.contains("Restart queued"));
        assert_eq!(
            take(&*stores, &id).unwrap(),
            Some(Request::Wait("installed updated dcl".into()))
        );
        request(&*stores, &id, None, true).unwrap();
        assert_eq!(
            take(&*stores, &id).unwrap(),
            Some(Request::Continue {
                reason: String::new(),
                goal_id: None,
            })
        );
        assert_eq!(take(&*stores, &id).unwrap(), None);
        let goal = crate::services::session_goals::set(&*stores, &id, "verify upgrade").unwrap();
        request(&*stores, &id, None, true).unwrap();
        assert_eq!(
            take(&*stores, &id).unwrap(),
            Some(Request::Continue {
                reason: String::new(),
                goal_id: Some(goal.id),
            })
        );
        assert_eq!(take(&*stores, &id).unwrap(), None);

        // The replacement refuses to continue a goal that is not running.
        let goal = crate::services::session_goals::active(&*stores, &id).unwrap().unwrap();
        crate::services::session_goals::pause(&*stores, &id, &goal.id, "Interrupted").unwrap();
        request(&*stores, &id, None, true).unwrap();
        assert!(matches!(
            take(&*stores, &id).unwrap(),
            Some(Request::Continue { goal_id: None, .. })
        ));

        request(&*stores, &id, None, true).unwrap();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let claim = || {
                barrier.wait();
                take(&*stores, &id).unwrap().is_some()
            };
            let peer = scope.spawn(claim);
            assert_ne!(claim(), peer.join().unwrap());
        });
    }
}
