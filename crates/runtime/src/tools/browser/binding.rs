use super::Backend;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, io::ErrorKind, path::Path};

#[derive(Serialize, Deserialize)]
pub(super) struct Binding {
    base: String,
    pub(super) id: i64,
    // Persist the host message ID, never the user's answer or any page data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) waiting_since: Option<String>,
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

/// The task a session gets when nothing else is bound. It is derived from the
/// session, so `dsb` in the session's shell can use it before the first
/// Browser call, and stays inside the exact integer range of JS.
fn default_task(session: &str) -> i64 {
    let digest = Sha256::digest(session.as_bytes());
    let head = u64::from_be_bytes(digest[..8].try_into().unwrap());
    ((head & ((1 << 52) - 1)) + 1) as i64
}

/// The task `dsb` in this session's shell should use.
pub(super) fn shell_task(root: &Path, session: &str) -> i64 {
    fs::read(path(root, session))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Binding>(&bytes).ok())
        .map_or_else(|| default_task(session), |bound| bound.id)
}

pub(super) fn saved(
    root: &Path,
    session: &str,
    backend: &Backend,
    requested: Option<i64>,
) -> Result<Option<i64>> {
    Ok(load(root, session, backend, requested)?.map(|bound| bound.id))
}

pub(super) fn load(
    root: &Path,
    session: &str,
    backend: &Backend,
    requested: Option<i64>,
) -> Result<Option<Binding>> {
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
    Ok(Some(bound))
}

pub(super) fn set_waiting(
    root: &Path,
    session: &str,
    backend: &Backend,
    id: i64,
    waiting: bool,
) -> Result<()> {
    let mut bound =
        load(root, session, backend, Some(id))?.context("Browser binding disappeared")?;
    bound.waiting_since = waiting.then(|| backend.typed_message.clone().unwrap_or_default());
    let path = path(root, session);
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    serde_json::to_writer(&mut file, &bound)?;
    file.persist(path)?;
    Ok(())
}

pub(super) fn bind(
    root: &Path,
    session: &str,
    backend: &Backend,
    requested: Option<i64>,
) -> Result<i64> {
    let path = path(root, session);
    let directory = path.parent().unwrap();
    let id = backend
        .host_task
        .or(requested)
        .unwrap_or_else(|| default_task(session));
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(
        &mut file,
        &Binding {
            base: backend.base.clone(),
            id,
            waiting_since: None,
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
