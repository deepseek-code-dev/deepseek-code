use axum::{extract::Query, http::StatusCode, routing::{delete, get, post}, Json, Router};
use deepseek_code_core::{fs::directories::MAX_DIRECTORY_ENTRIES, remote_project as remote};
use serde::Deserialize;
use super::super::AppState;

#[derive(Deserialize)]
struct DirectoriesQuery {
    path: Option<String>,
    #[serde(default)]
    hidden: bool,
}

/// One level of subdirectories on this machine, for the project folder picker
/// in browsers and the mobile app (Desktop uses the native dialog).
async fn directories(Query(query): Query<DirectoriesQuery>) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    tokio::task::spawn_blocking(move || {
        deepseek_code_core::fs::directories::list_directories(query.path.as_deref(), query.hidden)
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": error.to_string()}))))?
    .map(|listing| Json(serde_json::json!(listing)))
    .map_err(|error| (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": format!("{error:#}")}))))
}

type ApiError = (StatusCode, Json<serde_json::Value>);

fn invalid(error: impl std::fmt::Display) -> ApiError {
    (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": format!("{error:#}")})))
}

/// The data directory, unless this server hosts several accounts: they must
/// not log in to hosts with the SSH keys of the person who runs the server.
fn own_data_dir() -> Result<std::path::PathBuf, ApiError> {
    if deepseek_code_core::runtime::scoped_data_dir().is_some() {
        return Err((StatusCode::FORBIDDEN, Json(serde_json::json!({
            "error": "Remote folders are not available to the accounts of a shared server."
        }))));
    }
    crate::app_data_dir().map_err(invalid)
}

async fn remote_folders() -> Result<Json<serde_json::Value>, ApiError> {
    let data_dir = own_data_dir()?;
    let (hosts, folders) = tokio::task::spawn_blocking(move || {
        anyhow::Ok((remote::hosts(&data_dir)?, remote::Project::known(&data_dir)))
    })
    .await
    .map_err(invalid)?
    .map_err(invalid)?;
    let folders: std::collections::BTreeMap<_, _> = folders
        .into_iter()
        .map(|project| (project.local.to_string_lossy().into_owned(), project.label()))
        .collect();
    Ok(Json(serde_json::json!({"hosts": hosts, "folders": folders})))
}

#[derive(Deserialize)]
struct RemoteQuery {
    host: String,
    path: Option<String>,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    accept_key: bool,
}

/// One level of folders on an SSH host. A host that was never logged in to
/// answers with its key; the user accepts it with `accept_key`.
async fn remote_directories(Json(query): Json<RemoteQuery>) -> Result<Json<serde_json::Value>, ApiError> {
    let data_dir = own_data_dir()?;
    if !query.accept_key {
        if let Some(key) = remote::unknown_host_key(&data_dir, &query.host).await.map_err(invalid)? {
            return Ok(Json(serde_json::json!({"unknown_key": key})));
        }
    }
    let home = remote::prepare(&data_dir, &query.host).await.map_err(invalid)?;
    let folder = remote::browse(&data_dir, &query.host, query.path.as_deref().unwrap_or(&home))
        .await
        .map_err(invalid)?;
    let base = folder.path.trim_end_matches('/');
    let mut names = folder.folders;
    names.retain(|name| query.hidden || !name.starts_with('.'));
    let truncated = names.len().saturating_sub(MAX_DIRECTORY_ENTRIES);
    names.truncate(MAX_DIRECTORY_ENTRIES);
    let parent = base.rsplit_once('/').map(|(parent, _)| if parent.is_empty() { "/" } else { parent });
    Ok(Json(serde_json::json!({
        "path": folder.path,
        "parent": parent,
        "home": home,
        "roots": ["/"],
        "directories": names
            .iter()
            .map(|name| serde_json::json!({"name": name, "path": format!("{base}/{name}")}))
            .collect::<Vec<_>>(),
        "truncated": truncated,
    })))
}

#[derive(Deserialize)]
struct RemoteOpen {
    host: String,
    path: String,
}

async fn remote_open(Json(input): Json<RemoteOpen>) -> Result<Json<serde_json::Value>, ApiError> {
    let data_dir = own_data_dir()?;
    if let Some(key) = remote::unknown_host_key(&data_dir, &input.host).await.map_err(invalid)? {
        return Err(invalid(format!("The key of {} is not known:\n{key}", input.host)));
    }
    let project = remote::open(&data_dir, &input.host, &input.path).await.map_err(invalid)?;
    Ok(Json(serde_json::json!({"path": project.local, "label": project.label()})))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/filesystem/remote", get(remote_folders))
        .route("/api/filesystem/remote/directories", post(remote_directories))
        .route("/api/filesystem/remote/open", post(remote_open))
        .route("/api/filesystem/tree", get(super::super::fs_tree))
        .route("/api/filesystem/directories", get(directories))
        .route("/api/filesystem/read", get(super::super::fs_read))
        .route("/api/filesystem/write", post(super::super::fs_write))
        .route("/api/filesystem/create", post(super::super::fs_create))
        .route("/api/filesystem/delete", delete(super::super::fs_delete))
}
