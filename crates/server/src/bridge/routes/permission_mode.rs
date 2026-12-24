//! `GET`/`PUT /api/permissions/mode`: the permission mode of a conversation
//! (`conversation_id`), or of the execution host.
//!
//! Desktop's native commands and these routes act on the same PermissionManager,
//! so web and remote clients of a server can change the mode as Desktop does.
use axum::{extract::{Query, State}, http::StatusCode, routing::get, Json, Router};
use deepseek_code_core::{db::session_store::Stores, services::session_permission_mode};
use serde::Deserialize;
use std::sync::Arc;

use super::super::AppState;
use crate::permissions::{PermissionManager, PermissionMode};

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/permissions/mode", get(get_mode).put(put_mode))
}

#[derive(Deserialize)]
struct ModeRequest {
    mode: String,
    conversation_id: Option<String>,
}

#[derive(Deserialize)]
struct ModeQuery {
    conversation_id: Option<String>,
}

fn mode_body(manager: &PermissionManager) -> serde_json::Value {
    serde_json::json!({
        "mode": manager.get_mode().as_str(),
        "bypass_available": manager.bypass_available(),
    })
}

type Refused = (StatusCode, String);

fn parse_mode(manager: &PermissionManager, mode: &str) -> Result<PermissionMode, Refused> {
    let mode = PermissionMode::parse(mode).map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    if mode == PermissionMode::BypassPermissions && !manager.bypass_available() {
        return Err((StatusCode::FORBIDDEN, "Bypass is unavailable for this execution host".into()));
    }
    Ok(mode)
}

/// Reads, or first changes, the mode of one conversation, or of the host for
/// work that belongs to none.
fn mode_of(
    db: &Stores,
    host: &Arc<PermissionManager>,
    conversation: Option<&str>,
    change: Option<&str>,
) -> Result<serde_json::Value, Refused> {
    let internal = |error: anyhow::Error| (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"));
    let change = change.map(|mode| parse_mode(host, mode)).transpose()?;
    let Some(id) = conversation else {
        if let Some(mode) = change {
            host.set_mode(mode);
        }
        return Ok(mode_body(host));
    };
    let own = session_permission_mode::manager(db, id, host).map_err(internal)?;
    if let Some(mode) = change {
        session_permission_mode::set(db, id, &own, mode).map_err(internal)?;
    }
    Ok(mode_body(&own))
}

/// The mode chosen before a conversation existed. Bypass that this host does
/// not offer becomes the strictest interactive mode instead of a lost chat.
pub(super) fn save_initial(db: &Stores, host: &Arc<PermissionManager>, id: &str, mode: &str) -> anyhow::Result<()> {
    let mode = match PermissionMode::parse(mode)? {
        PermissionMode::BypassPermissions if !host.bypass_available() => PermissionMode::AskPermissions,
        mode => mode,
    };
    let own = session_permission_mode::manager(db, id, host)?;
    session_permission_mode::set(db, id, &own, mode)
}

type Reply = Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)>;

async fn reply(state: AppState, conversation: Option<String>, change: Option<String>) -> Reply {
    tokio::task::spawn_blocking(move || {
        mode_of(&state.db_manager, &state.permission_manager, conversation.as_deref(), change.as_deref())
    })
    .await
    .unwrap_or_else(|error| Err((StatusCode::INTERNAL_SERVER_ERROR, error.to_string())))
    .map(Json)
    .map_err(|(status, error)| (status, Json(serde_json::json!({ "error": error }))))
}

async fn get_mode(State(state): State<AppState>, Query(query): Query<ModeQuery>) -> Reply {
    reply(state, query.conversation_id, None).await
}

async fn put_mode(State(state): State<AppState>, Json(request): Json<ModeRequest>) -> Reply {
    reply(state, request.conversation_id, Some(request.mode)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::AuditLogger;

    fn host() -> (tempfile::TempDir, Stores, Arc<PermissionManager>) {
        let dir = tempfile::tempdir().unwrap();
        let db = Stores::open(dir.path()).unwrap();
        let manager = Arc::new(PermissionManager::new(Arc::new(AuditLogger::new(10))));
        manager.keep_mode_per_conversation();
        manager.set_mode(PermissionMode::Auto);
        (dir, db, manager)
    }

    #[test]
    fn a_conversation_keeps_its_mode_apart_from_the_host_and_others() {
        let (_dir, db, host) = host();
        for id in ["one", "two"] {
            db.create_conversation(id, None, None, false, Default::default()).unwrap();
        }
        save_initial(&db, &host, "one", "ask_permissions").unwrap();
        assert_eq!(mode_of(&db, &host, Some("one"), None).unwrap()["mode"], "ask_permissions");
        assert_eq!(mode_of(&db, &host, Some("two"), None).unwrap()["mode"], "auto");
        assert_eq!(mode_of(&db, &host, Some("two"), Some("plan_mode")).unwrap()["mode"], "plan_mode");
        assert_eq!(mode_of(&db, &host, None, None).unwrap()["mode"], "auto");
        assert_eq!(mode_of(&db, &host, Some("one"), None).unwrap()["mode"], "ask_permissions");
    }

    #[test]
    fn rejects_unknown_modes_and_unavailable_bypass() {
        let (_dir, db, host) = host();
        host.set_mode(PermissionMode::AcceptEdits);
        assert_eq!(mode_of(&db, &host, None, Some("everything")).unwrap_err().0, StatusCode::BAD_REQUEST);
        assert_eq!(mode_of(&db, &host, None, Some("bypass_permissions")).unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(host.get_mode(), PermissionMode::AcceptEdits);
        db.create_conversation("one", None, None, false, Default::default()).unwrap();
        save_initial(&db, &host, "one", "bypass_permissions").unwrap();
        assert_eq!(mode_of(&db, &host, Some("one"), None).unwrap()["mode"], "ask_permissions");
    }
}
