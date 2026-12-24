//! Which process receives messages for the accounts of an IM directory.
//!
//! Desktop, `dc-server` and `dcl im run` may share one data directory. Two of
//! them on one account would compete for its messages, so only the process that
//! holds `owner.lock` runs the channels. The system releases the lock when the
//! process ends, however it ends. `dcl im run` also holds `service.lock` for its
//! whole life: the other programs see it and hand the accounts over.

use crate::channels::BUILTIN_CHANNELS;
use crate::hub::ImHub;
use crate::{ImError, ImResult};
use deepseek_code_foundation::fs::OwnedFileLock;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

const OWNER_LOCK: &str = "owner.lock";
const OWNER_NAME: &str = "owner.name";
const SERVICE_LOCK: &str = "service.lock";
/// How often waiting programs look for a change.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(2);

pub(crate) fn try_lock(path: &Path) -> io::Result<Option<OwnedFileLock>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    OwnedFileLock::try_acquire(file)
}

/// Held by the one process that runs the channels.
pub struct Owner {
    _lock: OwnedFileLock,
}

/// Held by `dcl im run` from start to end.
pub struct Service {
    _lock: OwnedFileLock,
}

/// Ok(None) while another process has the accounts.
pub fn try_own(im_dir: &Path, program: &str) -> io::Result<Option<Owner>> {
    let Some(lock) = try_lock(&im_dir.join(OWNER_LOCK))? else {
        return Ok(None);
    };
    // Only for display; the lock alone decides.
    if let Err(error) = std::fs::write(im_dir.join(OWNER_NAME), program) {
        tracing::warn!(module = "IM_Owner", %error, "Could not write the owner's name");
    }
    Ok(Some(Owner { _lock: lock }))
}

/// Ok(None) while another `dcl im run` is up.
pub async fn try_service(im_dir: &Path) -> io::Result<Option<Service>> {
    // Other programs take this lock for an instant to see whether it is free,
    // and a service that restarts needs a moment to let go.
    for _ in 0..30 {
        if let Some(lock) = try_lock(&im_dir.join(SERVICE_LOCK))? {
            return Ok(Some(Service { _lock: lock }));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(None)
}

fn is_held(path: &Path) -> bool {
    path.exists() && matches!(try_lock(path), Ok(None))
}

/// Runs the channels in Desktop or `dc-server` while the accounts are free.
pub struct Host {
    hub: Arc<ImHub>,
    im_dir: PathBuf,
    program: String,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    owner: Option<Owner>,
    /// Channels started here. One the user stopped stays in, and stays stopped.
    started: HashSet<&'static str>,
}

impl Host {
    pub fn new(hub: Arc<ImHub>, im_dir: PathBuf, program: String) -> Self {
        Self { hub, im_dir, program, held: Mutex::default() }
    }

    pub async fn run(&self) {
        loop {
            if let Err(error) = self.check().await {
                tracing::warn!(module = "IM_Owner", %error, "Could not check who handles the IM accounts");
            }
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    }

    /// Take the accounts over, hand them over, or follow added and removed ones.
    pub async fn check(&self) -> ImResult<()> {
        let mut held = self.held.lock().await;
        if is_held(&self.im_dir.join(SERVICE_LOCK)) {
            if held.owner.is_some() {
                for id in std::mem::take(&mut held.started) {
                    self.hub.stop_channel(id).await;
                }
                // Let the connections close before the service opens its own.
                tokio::time::sleep(Duration::from_millis(300)).await;
                held.owner = None;
                tracing::info!(module = "IM_Owner", "Handed the IM accounts over to `dcl im run`");
            }
            return Ok(());
        }
        if held.owner.is_none() {
            held.owner = try_own(&self.im_dir, &self.program)?;
            if held.owner.is_none() {
                return Ok(());
            }
            tracing::info!(module = "IM_Owner", "Handling the IM accounts here");
        }
        let state = self.hub.state();
        state.sync_accounts_from_disk().await?;
        for &id in BUILTIN_CHANNELS {
            let configured = !state.list_channel_accounts(id).await.is_empty();
            if configured && held.started.insert(id) {
                if let Err(error) = self.hub.start_channel(id).await {
                    tracing::warn!(module = "IM_Owner", channel = %id, "Could not start the channel: {error}");
                }
            } else if !configured && held.started.remove(id) {
                self.hub.stop_channel(id).await;
            }
        }
        Ok(())
    }

    /// Start one channel at the user's request.
    pub async fn start_channel(&self, channel_id: &str) -> ImResult<()> {
        let mut held = self.held.lock().await;
        if held.owner.is_none() {
            let owner = self.other_owner_name().unwrap_or_else(|| "another program".into());
            return Err(ImError::Protocol(format!("{owner} handles the IM accounts now")));
        }
        self.hub.start_channel(channel_id).await?;
        if let Some(id) = BUILTIN_CHANNELS.iter().find(|id| **id == channel_id) {
            held.started.insert(id);
        }
        Ok(())
    }

    /// The other program that has the accounts, if one does.
    pub async fn other_owner(&self) -> Option<String> {
        let held = self.held.lock().await;
        if held.owner.is_some() {
            return None;
        }
        self.other_owner_name()
    }

    fn other_owner_name(&self) -> Option<String> {
        if !is_held(&self.im_dir.join(OWNER_LOCK)) {
            return None;
        }
        std::fs::read_to_string(self.im_dir.join(OWNER_NAME))
            .ok()
            .filter(|name| !name.trim().is_empty())
    }
}

#[cfg(test)]
#[path = "ownership_tests.rs"]
mod tests;
