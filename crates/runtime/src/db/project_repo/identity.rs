//! The marker identifies a project, not a grant. Only an already trusted local
//! directory can carry its binding across a rename. A copy gets a fresh ID.
use super::{get_project, insert_project, normalize_folders, require_trusted, ProjectRow};
use crate::memory::files::{MemoryFileError, SafeDir};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{io::ErrorKind, path::Path};
use uuid::Uuid;

mod recovery;
pub use recovery::{RecoveryTarget, WorkspaceRecovery};
pub(crate) use recovery::WorkspaceConflict;

const MARKER: &str = "deepseek-code.local.json";
/// The marker's path in a project. dcl writes it, so it is no user content.
pub(crate) const MARKER_PATH: &str = ".agents/deepseek-code.local.json";
const DIR: &str = crate::tools::sandbox::PROJECT_SETTINGS_DIR;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u8,
    project_id: Uuid,
}

fn read(root: &std::sync::Arc<SafeDir>) -> Result<Option<String>> {
    let dir = match root.child_existing(DIR) {
        Err(MemoryFileError::Io(e)) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let Some(bytes) = dir.read(MARKER, 1024)? else {
        return Ok(None);
    };
    let marker: Marker =
        serde_json::from_slice(&bytes).context("Invalid .agents/deepseek-code.local.json")?;
    ensure!(
        marker.version == 1 && marker.project_id.get_version_num() == 4,
        "Invalid project identity"
    );
    Ok(Some(marker.project_id.to_string()))
}

fn fingerprint(root: &SafeDir) -> Result<String> {
    let (device, file) = root.identity()?;
    Ok(format!("{device}:{file}"))
}

fn stored(conn: &Connection, id: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT root_identity FROM deepseek_code_projects WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
}

fn private(path: &Path) -> bool {
    dirs::home_dir()
        .and_then(|home| home.canonicalize().ok())
        .is_some_and(|home| dunce::simplified(&home) == path)
}

fn relocate(conn: &Connection, id: &str, old: &Path, new: &Path, now: &str) -> Result<ProjectRow> {
    let path = new.to_str().context("Invalid workspace path")?;
    let mut query = conn.prepare(
        "SELECT id,workspace_path FROM deepseek_code_conversations WHERE project_id=?1
         AND id NOT IN (SELECT conversation_id FROM deepseek_code_conversation_worktrees)",
    )?;
    let sessions = query
        .query_map([id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        conn.execute(
            "UPDATE deepseek_code_project_folders SET path=?1 WHERE project_id=?2 AND sort_order=0",
            params![path, id]
        )? == 1,
        "Project primary folder changed"
    );
    conn.execute(
        "UPDATE deepseek_code_projects SET workspace_path=?1,updated_at=?2 WHERE id=?3",
        params![path, now, id],
    )?;
    let sharded = conn.prepare("SELECT 1 FROM pragma_table_info('deepseek_code_conversations') WHERE name='metadata_revision'")?.exists([])?;
    let mut update = conn.prepare(if sharded {
        "UPDATE deepseek_code_conversations SET workspace_path=?1,metadata_revision=metadata_revision+1 WHERE id=?2"
    } else {
        "UPDATE deepseek_code_conversations SET workspace_path=?1 WHERE id=?2"
    })?;
    for (session, cwd) in sessions {
        if cwd
            .as_deref()
            .is_some_and(|p| !Path::new(p).starts_with(old))
        {
            continue;
        }
        let relative = cwd
            .as_deref()
            .and_then(|dir| Path::new(dir).strip_prefix(old).ok());
        let moved = relative
            .filter(|dir| {
                !dir.as_os_str().is_empty()
                    && dir
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
            })
            .map_or_else(|| new.to_owned(), |dir| new.join(dir));
        update.execute(params![
            moved.to_str().context("Invalid session path")?,
            session
        ])?;
    }
    require_trusted(conn, id)
}

fn marker_bytes(id: &str) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec_pretty(&Marker {
        version: 1,
        project_id: Uuid::parse_str(id)?,
    })?)
}

/// The marker describes this computer only. Untracked, it would make a clean
/// repository look changed to the user and to every check for a clean tree.
/// Git's own per-clone list keeps it out without touching a tracked file.
fn hide_from_git(root: &Path) {
    let Some(git) = root.ancestors().map(|dir| dir.join(".git")).find(|git| git.exists()) else {
        return;
    };
    let list = git.join("info/exclude");
    let link = |path: &Path| path.symlink_metadata().is_ok_and(|meta| meta.is_symlink());
    if !git.join("HEAD").is_file() || link(&git) || link(&git.join("info")) || link(&list) {
        return;
    }
    let text = match std::fs::read_to_string(&list) {
        Err(error) if error.kind() != ErrorKind::NotFound => return,
        text => text.unwrap_or_default(),
    };
    if text.lines().any(|line| line.trim() == MARKER) {
        return;
    }
    let gap = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
    let add = || -> std::io::Result<()> {
        use std::io::Write;
        std::fs::create_dir_all(git.join("info"))?;
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&list)?
            .write_all(format!("{gap}{MARKER}\n").as_bytes())
    };
    // The project works without it, for example in a read-only repository.
    if let Err(error) = add() {
        tracing::debug!(%error, "Cannot hide the project marker from Git");
    }
}

fn claim(root: &std::sync::Arc<SafeDir>, id: &str) -> Result<Option<String>> {
    let claimed = claim_marker(root, id)?;
    if claimed.is_some() {
        hide_from_git(root.path());
    }
    Ok(claimed)
}

fn claim_marker(root: &std::sync::Arc<SafeDir>, id: &str) -> Result<Option<String>> {
    if let Some(existing) = read(root)? {
        return Ok(Some(existing));
    }
    // Linked worktrees are disposable. A new untracked (even ignored) file
    // there would prevent safe delivery and worktree cleanup. Pin the checkout
    // locally, like a read-only directory, unless it already has a marker.
    if root.path().join(".git").is_file() {
        return Ok(None);
    }
    let bytes = marker_bytes(id)?;
    match root
        .child(DIR)
        .and_then(|dir| dir.atomic_create(MARKER, &bytes))
    {
        Ok(()) => Ok(Some(id.to_owned())),
        // Independent data directories don't share a database lock. Validate
        // the winner through the same local trust and copy checks as any marker.
        Err(MemoryFileError::Io(e)) if e.kind() == ErrorKind::AlreadyExists => {
            Ok(Some(read(root)?.context("Project identity disappeared")?))
        }
        Err(MemoryFileError::Io(e))
            if matches!(
                e.kind(),
                ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn prepare_identity(
    id: &str,
    root: &std::sync::Arc<SafeDir>,
    existing: Option<&str>,
) -> Result<String> {
    let mut identity = fingerprint(root)?;
    if existing.is_none() {
        identity.push_str(":readonly");
    } else if existing != Some(id) {
        root.child_existing(DIR)?
            .atomic_write(MARKER, &marker_bytes(id)?)?;
    }
    root.verify()?;
    if !identity.ends_with(":readonly") {
        ensure!(
            read(root)?.as_deref() == Some(id),
            "Project identity changed during selection"
        );
    }
    Ok(identity)
}

/// Desktop projects do not write anything to a folder before explicit trust.
pub(super) fn bind_primary(conn: &Connection, id: &str) -> Result<()> {
    let project = get_project(conn, id)?.context("Project not found")?;
    let Some(primary) = project.folders.first().filter(|f| f.trusted) else {
        return Ok(());
    };
    let path = Path::new(&primary.path);
    if private(path) || Uuid::parse_str(id).is_err() {
        return Ok(());
    }
    let root = SafeDir::root(path)?;
    let existing = claim(&root, id)?;
    ensure!(
        existing.as_deref().is_none_or(|other| other == id),
        "The selected directory already belongs to a different project"
    );
    let identity = prepare_identity(id, &root, existing.as_deref())?;
    conn.execute(
        "UPDATE deepseek_code_projects SET root_identity=?1 WHERE id=?2",
        params![identity, id],
    )?;
    Ok(())
}

/// Binds a project to its directory again after both moved together. The marker
/// must still name the project.
pub(crate) fn rebind_moved(conn: &Connection, id: &str) -> Result<()> {
    let project = get_project(conn, id)?.context("Project not found")?;
    if stored(conn, id)?.is_none() {
        return Ok(());
    }
    let path = project.workspace_path.context("Missing project root")?;
    let marker = read(&SafeDir::root(Path::new(&path))?)?;
    ensure!(marker.as_deref() == Some(id), "Project identity file changed");
    bind_primary(conn, id)
}

pub(crate) fn verify_primary(conn: &Connection, project: &ProjectRow) -> Result<()> {
    let Some(saved) = stored(conn, &project.id)? else {
        return Ok(());
    };
    let path = Path::new(
        project
            .workspace_path
            .as_deref()
            .context("Missing project root")?,
    );
    ensure!(
        project
            .folders
            .first()
            .is_some_and(|f| Path::new(&f.path) == path),
        "Project primary folder changed"
    );
    let root = SafeDir::root(path)?;
    let expected = saved.strip_suffix(":readonly").unwrap_or(&saved);
    ensure!(
        fingerprint(&root)? == expected,
        WorkspaceConflict::Replaced(project.id.clone())
    );
    let marker = read(&root)?;
    ensure!(
        marker.as_ref() == Some(&project.id) || (marker.is_none() && saved.ends_with(":readonly")),
        "Project identity file changed; verify the project before continuing"
    );
    Ok(())
}

pub(crate) fn trusted_workspace(conn: &Connection, path: &Path) -> Result<Option<ProjectRow>> {
    let project = registered_workspace(conn, path)?;
    if let Some(project) = &project {
        super::validate_selection(conn, project, &[])?;
    }
    Ok(project)
}

/// Lookup only, not authorization. Callers must validate the selected scope.
/// Only consult registered roots on the way up, and never cross a nested repository.
pub(crate) fn registered_workspace(conn: &Connection, path: &Path) -> Result<Option<ProjectRow>> {
    let path = path.canonicalize()?;
    let path = dunce::simplified(&path);
    let mut query = conn.prepare_cached("SELECT id FROM deepseek_code_projects WHERE workspace_path=?1 AND is_archived=0 ORDER BY root_identity IS NOT NULL DESC,updated_at DESC,id LIMIT 1")?;
    let mut secondary = conn.prepare_cached(
        "SELECT p.id, p.name, p.workspace_path FROM deepseek_code_project_folders f
         JOIN deepseek_code_projects p ON f.project_id=p.id
         WHERE f.path=?1 AND f.sort_order>0 AND f.trusted=1 AND p.is_archived=0
         ORDER BY p.name, p.id LIMIT 6",
    )?;
    for candidate in path.ancestors() {
        if candidate != path && private(candidate) {
            break;
        }
        let id: Option<String> = query
            .query_row(
                [candidate.to_str().context("Invalid workspace path")?],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = id {
            return get_project(conn, &id);
        }
        if private(candidate) || candidate.join(DIR).join(MARKER).try_exists()? {
            break;
        }
        // A shared secondary root must not silently select one project's notes.
        let folder = candidate.to_str().context("Invalid workspace path")?;
        let matches = secondary
            .query_map([folder], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if matches.len() > 1 {
            let label = |s: &str| s.replace(char::is_control, "?");
            let mut message = format!("Folder belongs to several projects: {}", label(folder));
            for (_, name, primary) in matches.iter().take(5) {
                message.push_str(&format!(
                    "\n  - {}: {}",
                    label(name),
                    label(primary.as_deref().unwrap_or("(no primary folder)"))
                ));
            }
            if matches.len() > 5 {
                message.push_str("\n  ... more projects omitted");
            }
            anyhow::bail!(
                "{message}\nStart with dcl -C <primary folder> using a folder listed above, \
                 or choose a folder that isn't shared. To edit project folders after startup, \
                 run /project and open Directories."
            );
        }
        if let Some((id, _, _)) = matches.first() {
            let project = get_project(conn, id)?.context("Project not found")?;
            let primary = project.folders.first().context("Missing project root")?;
            if !private(Path::new(&primary.path)) {
                return Ok(Some(project));
            }
            super::validate_selection(conn, &project, &[])?;
        }
        if candidate.join(".git").try_exists()? {
            break;
        }
    }
    Ok(None)
}

/// The marker is durable before the shard is built. New trust records must
/// still commit atomically with the session, even during crash recovery.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct Reservation {
    pub id: String,
    pub path: String,
    identity: Option<String>,
}

impl Reservation {
    pub(crate) fn publish(&self, conn: &Connection) -> Result<ProjectRow> {
        let directory = Path::new(&self.path);
        if let Some(project) = trusted_workspace(conn, directory)? {
            ensure!(
                project.id == self.id
                    && project.workspace_path.as_ref() == Some(&self.path)
                    && project.folders.len() == 1
                    && stored(conn, &self.id)? == self.identity,
                "Workspace changed during project registration"
            );
            return Ok(project);
        }
        ensure!(
            get_project(conn, &self.id)?.is_none(),
            "Project already registered elsewhere"
        );
        check_unbound_memory(conn, &self.id)?;
        let name = directory.file_name().unwrap_or_default().to_string_lossy();
        let now = chrono::Utc::now().to_rfc3339();
        insert_project(
            conn,
            &self.id,
            &name,
            None,
            None,
            Some(&self.path),
            false,
            &now,
            &now,
        )?;
        conn.execute("INSERT INTO deepseek_code_project_folders(project_id,path,trusted,sort_order) VALUES(?1,?2,1,0)", params![self.id,self.path])?;
        conn.execute(
            "UPDATE deepseek_code_projects SET root_identity=?1 WHERE id=?2",
            params![self.identity, self.id],
        )?;
        require_trusted(conn, &self.id)
    }
}

fn check_unbound_memory(conn: &Connection, id: &str) -> Result<()> {
    // A deleted project may still have private notes. An unregistered
    // checkout must not resurrect those notes just by supplying its UUID.
    if let Some(data) = conn.path().and_then(|p| Path::new(p).parent()) {
        ensure!(
            !data.join("data/memory/projects").join(id).try_exists()?,
            "Project memory already exists without a local binding"
        );
    }
    Ok(())
}

pub(crate) enum Workspace {
    Existing(ProjectRow, Vec<String>),
    New(Reservation),
}

pub(crate) fn open_workspace(conn: &Connection, path: &Path) -> Result<ProjectRow> {
    match prepare_workspace(conn, path, false)? {
        Workspace::Existing(project, _) => Ok(project),
        Workspace::New(reservation) => reservation.publish(conn),
    }
}

/// Must be called under the directory database writer.
pub(crate) fn prepare_workspace(
    conn: &Connection,
    path: &Path,
    interactive: bool,
) -> Result<Workspace> {
    let path = normalize_folders(&[path.to_str().context("Invalid workspace path")?.to_owned()])?
        .remove(0);
    let directory = Path::new(&path);
    if let Some(project) = registered_workspace(conn, directory)? {
        let excluded = if interactive {
            super::missing_secondary(&project)?
        } else {
            Vec::new()
        };
        super::validate_selection(conn, &project, &excluded)?;
        if project.workspace_path.as_ref() == Some(&path) && stored(conn, &project.id)?.is_none() {
            bind_primary(conn, &project.id)?;
        }
        return Ok(Workspace::Existing(project, excluded));
    }
    if let Some(project) = reconnect(conn, directory, None)? {
        return Ok(Workspace::Existing(project, Vec::new()));
    }
    let root = SafeDir::root(directory)?;
    let private = private(directory);
    let proposed = Uuid::new_v4().to_string();
    let existing = if private {
        None
    } else {
        claim(&root, &proposed)?
    };
    let mut id = existing.clone().unwrap_or(proposed);
    if let Some(project) = get_project(conn, &id)? {
        let old = project
            .workspace_path
            .as_deref()
            .context("Missing original workspace path")?;
        ensure!(Path::new(old).try_exists()?, "Cannot verify the move; update and trust the new primary directory in project settings");
        ensure!(
            stored(conn, &id)?.as_deref() != Some(&fingerprint(&root)?),
            WorkspaceConflict::Moved(id.clone())
        );
        id = Uuid::new_v4().to_string();
    }
    check_unbound_memory(conn, &id)?;
    let identity = (!private)
        .then(|| prepare_identity(&id, &root, existing.as_deref()))
        .transpose()?;
    Ok(Workspace::New(Reservation { id, path, identity }))
}

/// A resume must never create a project or claim an unrelated launch folder.
/// Both a locally trusted root and its original file identity are required.
pub(crate) fn moved_primary<'a>(
    conn: &Connection,
    directory: &'a Path,
    session: Option<&str>,
) -> Result<Option<(String, String, &'a Path)>> {
    for ancestor in dunce::simplified(directory).ancestors() {
        if private(ancestor) {
            break;
        }
        if ancestor.join(DIR).join(MARKER).try_exists()? {
            let root = SafeDir::root(ancestor)?;
            let Some(id) = read(&root)? else { break };
            let Some(project) = get_project(conn, &id)? else {
                break;
            };
            let Some(old) = project.workspace_path else {
                break;
            };
            if project.is_archived
                || Path::new(&old) == ancestor
                || Path::new(&old).try_exists()?
                || !project
                    .folders
                    .first()
                    .is_some_and(|f| f.trusted && f.path == old)
                || stored(conn, &id)?.as_deref() != Some(&fingerprint(&root)?)
            {
                break;
            }
            if let Some(session) = session {
                let matches: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM deepseek_code_conversations WHERE id=?1 AND project_id=?2 AND workspace_mode='code' AND archived=0)",
                    params![session,id], |r| r.get(0))?;
                if !matches {
                    break;
                }
            }
            return Ok(Some((id, old, ancestor)));
        }
        if ancestor.join(".git").try_exists()? {
            break;
        }
    }
    Ok(None)
}

pub(crate) fn reconnect(
    conn: &Connection,
    directory: &Path,
    session: Option<&str>,
) -> Result<Option<ProjectRow>> {
    let Some((id, old, new)) = moved_primary(conn, directory, session)? else {
        return Ok(None);
    };
    relocate(
        conn,
        &id,
        Path::new(&old),
        new,
        &chrono::Utc::now().to_rfc3339(),
    )
    .map(Some)
}

#[cfg(test)]
mod tests;
