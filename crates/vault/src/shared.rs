//! The agent owns the key. Editing requires the original live REPL or a
//! master-password proof scoped to this agent and the connecting process.
use crate::{Entry, Fields, State, Vault, Zeroizing};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) mod agent;
mod identity;
#[cfg(test)]
mod tests;
pub(super) use identity::top_level_terminal;

#[derive(Serialize, Deserialize)]
enum Request {
    Ping,
    List,
    Audit,
    Resolve(String, String),
    Insert(String, String),
    Save(Option<String>),
    Delete(String),
    Lock,
}

#[derive(Clone)]
pub(super) struct Peer {
    db: PathBuf,
    pub(super) id: [u8; 16],
    owner: bool,
    pub(super) proof: Option<Zeroizing<Vec<u8>>>,
}

// Unix sun_path can be shorter than the data directory. The private locator
// contains only a random socket name, not a bearer capability or a credential.
fn endpoint(id: [u8; 16]) -> PathBuf {
    format!("/tmp/dcl-vault-{:032x}.sock", u128::from_be_bytes(id)).into()
}

fn locator(db: &Path) -> Result<fs::File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(db.with_file_name("frontend.lock"))?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o077 == 0);
    Ok(file)
}

fn send(stream: &mut UnixStream, bytes: &[u8]) -> Result<()> {
    stream.write_all(&u32::try_from(bytes.len())?.to_be_bytes())?;
    stream.write_all(bytes)?;
    Ok(())
}

fn receive(stream: &mut UnixStream, max: usize) -> Result<Zeroizing<Vec<u8>>> {
    let mut len = [0; 4];
    stream.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    ensure!(len <= max);
    let mut bytes = Zeroizing::new(vec![0; len]);
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

impl Peer {
    pub(super) fn discover(db: &Path) -> Option<Self> {
        if !db.with_file_name("frontend.lock").is_file() {
            return None;
        }
        let mut file = locator(db).ok()?;
        if file.try_lock().is_ok() {
            return None; // owner exited, possibly without cleaning up
        }
        let mut id = [0; 16];
        file.read_exact(&mut id).ok()?;
        let mut peer = Self {
            db: db.into(),
            id,
            owner: false,
            proof: None,
        };
        peer.owner = peer.call(Request::Ping).ok()?.as_slice() == [1];
        Some(peer)
    }

    fn start(&self, operation: Request) -> Result<UnixStream> {
        let mut stream = UnixStream::connect(endpoint(self.id))
            .context("Vault owner unavailable; unlock locally with /vault")?;
        authenticate(&stream)?;
        send(&mut stream, self.db.as_os_str().as_encoded_bytes())?;
        send(&mut stream, &serde_json::to_vec(&operation)?)?;
        Ok(stream)
    }

    fn call(&self, operation: Request) -> Result<Zeroizing<Vec<u8>>> {
        let mut stream = self.start(operation)?;
        receive(&mut stream, 1 << 20).context("Vault locked or request denied; check /vault")
    }

    pub(super) fn insert_field(
        &self,
        name: &str,
        field: &str,
        value: Zeroizing<String>,
    ) -> Result<()> {
        let mut stream = self.start(Request::Insert(name.into(), field.into()))?;
        // Wait for the owner to verify the database before sending any secret.
        // A separate raw frame keeps the value out of JSON and its scratch buffers.
        receive(&mut stream, 0).context("Vault locked or request denied; check /vault")?;
        send(&mut stream, value.as_bytes())?;
        drop(value);
        receive(&mut stream, 0).context("Vault field not confirmed; check /vault")?;
        Ok(())
    }

    pub(super) fn available(&self) -> bool {
        self.call(Request::Ping).is_ok()
    }

    pub(super) fn can_manage(&self) -> bool {
        self.owner || self.proof.is_some()
    }

    fn management_request(&self, request: Request) -> Result<UnixStream> {
        ensure!(self.can_manage());
        let mut stream = self.start(request)?;
        // Keep the proof out of JSON, like credential values.
        let proof = self.proof.as_ref().map_or(&[][..], |p| p.as_slice());
        send(&mut stream, proof)?;
        Ok(stream)
    }

    pub(super) fn save(
        &self,
        original: Option<&str>,
        entry: &Entry,
        values: &Fields,
    ) -> Result<()> {
        ensure!(values.keys().all(|name| entry.fields.contains(name)));
        let mut stream = self.management_request(Request::Save(original.map(str::to_owned)))?;
        receive(&mut stream, 0)?;
        send(&mut stream, &serde_json::to_vec(entry)?)?;
        // An empty frame keeps an existing field. Never serialize values into JSON.
        for field in &entry.fields {
            let bytes = match values.get(field) {
                Some(value) => {
                    ensure!(!value.is_empty());
                    value.as_bytes()
                }
                None => &[],
            };
            send(&mut stream, bytes)?;
        }
        receive(&mut stream, 0).map(drop)
    }

    pub(super) fn delete(&self, name: &str) -> Result<()> {
        let mut stream = self.management_request(Request::Delete(name.into()))?;
        receive(&mut stream, 0).map(drop)
    }

    pub(super) fn lock(&self) -> Result<()> {
        self.call(Request::Lock).map(drop)
    }

    pub(super) fn list(&self) -> Result<Vec<Entry>> {
        Ok(serde_json::from_slice(&self.call(Request::List)?)?)
    }

    pub(super) fn audit(&self) -> Result<Vec<String>> {
        Ok(serde_json::from_slice(&self.call(Request::Audit)?)?)
    }

    pub(super) fn resolve(&self, name: &str, field: &str) -> Result<Zeroizing<String>> {
        let bytes = self.call(Request::Resolve(name.into(), field.into()))?;
        Ok(Zeroizing::new(std::str::from_utf8(&bytes)?.to_owned()))
    }
}

fn authenticate(stream: &UnixStream) -> Result<i32> {
    let timeout = Some(Duration::from_secs(2));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    identity::verify(stream)
}

fn respond(
    stream: &mut UnixStream,
    db: &Path,
    vault: &Vault,
    owner: i32,
    id: &[u8; 16],
) -> Result<bool> {
    let pid = authenticate(stream)?;
    // Reparenting on exit prevents a reused PID from inheriting edit rights.
    // SAFETY: getppid takes no arguments and has no failure case.
    let is_owner = pid == owner && unsafe { libc::getppid() } == owner;
    ensure!(receive(stream, 8192)?.as_slice() == db.as_os_str().as_encoded_bytes());
    let request = serde_json::from_slice(&receive(stream, 1024)?)?;
    // A database error must never prevent an authenticated lock request.
    if !matches!(request, Request::Lock) {
        ensure!(vault.state()? == State::Unlocked);
    }
    if matches!(request, Request::Save(_) | Request::Delete(_)) {
        let proof = receive(stream, 64)?;
        if !is_owner {
            vault.check_management_proof(id, pid as u32, &proof)?;
        }
    }
    match request {
        Request::Ping => send(stream, &[u8::from(is_owner)])?,
        Request::List => send(stream, &serde_json::to_vec(&vault.list()?)?)?,
        Request::Audit => send(stream, &serde_json::to_vec(&vault.audit()?)?)?,
        Request::Resolve(name, field) => {
            send(stream, vault.resolve_field(&name, &field)?.as_bytes())?
        }
        Request::Insert(name, field) => {
            send(stream, &[])?;
            let bytes = receive(stream, crate::storage::MAX_FIELD_BYTES)?;
            let value = Zeroizing::new(std::str::from_utf8(&bytes)?.to_owned());
            drop(bytes);
            vault.insert_field(&name, &field, value)?;
            send(stream, &[])?;
        }
        Request::Save(original) => {
            send(stream, &[])?;
            let entry: Entry = serde_json::from_slice(&receive(stream, 1 << 20)?)?;
            let mut values = Fields::new();
            for field in &entry.fields {
                let bytes = receive(stream, crate::storage::MAX_FIELD_BYTES)?;
                if !bytes.is_empty() {
                    let value = Zeroizing::new(std::str::from_utf8(&bytes)?.to_owned());
                    values.insert(field.clone(), value);
                }
            }
            vault.save_from(original.as_deref(), &entry, &values)?;
            send(stream, &[])?;
        }
        Request::Delete(name) => {
            vault.delete(&name)?;
            send(stream, &[])?;
        }
        Request::Lock => return Ok(true),
    }
    Ok(false)
}

fn serve(db: &Path, vault: Vault, parent: i32, mut bootstrap: UnixStream) -> Result<()> {
    let executable = std::env::current_exe()?;
    let image = fs::metadata(&executable)?;
    let mut owner = locator(db)?;
    owner
        .try_lock()
        .context("Vault already shared by another agent")?;
    let id = crate::storage::random()?;
    let socket = endpoint(id);
    let listener = UnixListener::bind(&socket)?;
    let result = (|| -> Result<UnixStream> {
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        owner.write_all(&id)?;
        bootstrap.write_all(&id)?;
        drop(bootstrap);
        loop {
            let (mut stream, _) = listener.accept()?;
            // Retire on the first connection after a binary upgrade. A new
            // installation must not inherit the old image's unlocked key.
            let current = fs::metadata(&executable)?;
            ensure!(current.dev() == image.dev() && current.ino() == image.ino());
            if matches!(respond(&mut stream, db, &vault, parent, &id), Ok(true)) {
                return Ok(stream);
            }
        }
    })();
    vault.lock();
    drop(listener);
    let _ = fs::remove_file(socket);
    drop(owner);
    // Acknowledge only after the key, socket and exclusive lock are gone.
    send(&mut result?, &[])
}
