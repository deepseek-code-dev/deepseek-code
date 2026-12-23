use super::super::AppState;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use axum::{
    routing::{get, post},
    Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

/// `view` names the operation and the file to ask the host of a remote
/// project for; an operation without it needs a folder on this computer.
async fn in_workspace<F>(
    state: AppState,
    id: String,
    view: Option<(&str, &str)>,
    operation: F,
) -> Result<Json<Value>, (StatusCode, Json<Value>)>
where
    F: FnOnce(&std::path::Path) -> anyhow::Result<Value> + Send + 'static,
{
    let failed = |error: String| (StatusCode::BAD_REQUEST, Json(json!({"error": error})));
    let workspace = tokio::task::spawn_blocking(move || {
        use deepseek_code_core::db::session_store::SessionAccess;
        let shard=state.db_manager.open_session(&id)?;
        anyhow::ensure!(shard.select_session(&id)?.workspace_project()?.is_some(),"Select a project first");
        Ok(shard.workspace()?)
    })
    .await
    .map_err(|error| failed(error.to_string()))?
    .map_err(|error: anyhow::Error| failed(error.to_string()))?;
    if deepseek_code_core::remote_project::Project::of(&workspace).is_some() {
        let Some((name, file)) = view else {
            return Err(failed("This folder is on a remote host and cannot be opened here.".into()));
        };
        return deepseek_code_core::remote_project::view(&workspace, name, "", file, "")
            .await
            .map(Json)
            .map_err(|error| failed(error.to_string()));
    }
    let result = tokio::task::spawn_blocking(move || operation(&workspace)).await;
    match result {
        Ok(Ok(value)) => Ok(Json(value)),
        error => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": match error {
                Ok(Err(e)) => e.to_string(), Err(e) => e.to_string(), _ => unreachable!()
            }})),
        )),
    }
}

async fn changes(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    in_workspace(state, id, Some(("changes", "")), |cwd| {
        Ok(serde_json::to_value(crate::worktree::changes::summary(
            cwd,
        )?)?)
    })
    .await
}

#[derive(Deserialize)]
struct DiffQuery {
    file: String,
}
async fn file_diff(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<DiffQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let file = query.file.clone();
    in_workspace(state, id, Some(("change", &file)), move |cwd| {
        Ok(serde_json::to_value(crate::worktree::changes::diff(
            cwd,
            &query.file,
        )?)?)
    })
    .await
}

#[derive(Deserialize)]
struct Action {
    action: String,
}
async fn workspace_action(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(action): Json<Action>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    in_workspace(state, id, None, move |cwd| {
        crate::worktree::changes::open_workspace(cwd, &action.action)?;
        Ok(json!({"ok": true}))
    })
    .await
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/conversations/{id}/git", get(changes))
        .route("/api/conversations/{id}/git/diff", get(file_diff))
        .route("/api/conversations/{id}/git/action", post(workspace_action))
        .route("/api/git/status", get(super::super::git_status_handler))
        .route("/api/git/log", get(super::super::git_log_handler))
        .route("/api/git/diff", get(super::super::git_diff_handler))
        .route("/api/git/commit", post(super::super::git_commit_handler))
        .route("/api/git/push", post(super::super::git_push_handler))
        .route("/api/git/pull", post(super::super::git_pull_handler))
}
