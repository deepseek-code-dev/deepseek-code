use super::Backend;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, io::ErrorKind, path::Path};

#[derive(Serialize, Deserialize)]
struct Binding {
    base: String,
    id: i64,
}

pub(super) fn number(v: &Value) -> Result<i64> {
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| *n > 0)
        .context("Expected a positive numeric dsb task ID")
}

fn path(root: &Path, session: &str) -> std::path::PathBuf {
    crate::data_layout::DataLayout::from_root(root)
        .state_dir("browser-bindings")
        .join(format!("{:x}.json", Sha256::digest(session.as_bytes())))
}

pub(super) fn saved(
    root: &Path,
    session: &str,
    backend: &Backend,
    requested: Option<i64>,
) -> Result<Option<i64>> {
    ensure!(!session.is_empty(), "Browser requires a session");
    if let (Some(host), Some(id)) = (backend.host_task, requested) {
        ensure!(id == host, "task_id conflicts with DSB_TASK_ID");
    }
    let requested = backend.host_task.or(requested);
    let bytes = match fs::read(path(root, session)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let bound: Binding = serde_json::from_slice(&bytes).context("Invalid saved Browser binding")?;
    ensure!(
        bound.base == backend.base,
        "This session is bound to a different dsb endpoint"
    );
    ensure!(
        bound.id > 0 && requested.is_none_or(|id| id == bound.id),
        "This session is already bound to dsb task {}",
        bound.id
    );
    Ok(Some(bound.id))
}

pub(super) fn bind(
    root: &Path,
    session: &str,
    backend: &Backend,
    requested: Option<i64>,
) -> Result<i64> {
    let path = path(root, session);
    let directory = path.parent().unwrap();
    // Stay inside the exact integer range of JS (ToolScript / provider clients).
    let id = backend
        .host_task
        .or(requested)
        .unwrap_or_else(|| ((uuid::Uuid::new_v4().as_u128() & ((1 << 52) - 1)) + 1) as i64);
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(
        &mut file,
        &Binding {
            base: backend.base.clone(),
            id,
        },
    )?;
    match file.persist_noclobber(&path) {
        Ok(_) => Ok(id),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {
            saved(root, session, backend, requested)?.context("Browser binding disappeared")
        }
        Err(e) => Err(e.into()),
    }
}
