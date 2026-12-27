use super::{valid_name, Entry, Fields, Zeroizing};
use aes_gcm::{
    aead::{rand_core::RngCore, Aead, OsRng, Payload},
    Aes256Gcm, KeyInit, Nonce,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) type Key = Zeroizing<[u8; 32]>;
// None means explicitly locked. Never hand keys to a worker or persist an unlock.
static KEYS: LazyLock<Mutex<HashMap<PathBuf, Option<Key>>>> = LazyLock::new(Default::default);
const CHECK: &[u8] = b"deepseek-code-vault/v1";
#[cfg(any(target_os = "macos", target_os = "linux"))]
const MANAGEMENT: &[u8] = b"vault-management/v1";
const RECORD: &[u8] = b"credential/v1";
// Authenticated payload prefix. Legacy records start directly with a JSON object.
const MULTI_FIELD: u8 = 2;
const AUDIT: &[u8] = b"audit/v1";
pub(super) const MAX_FIELD_BYTES: usize = 65536;

fn valid_value(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_FIELD_BYTES && !value.contains('\0')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    New,
    Locked,
    Unlocked,
}

#[derive(Clone)]
pub struct Vault {
    path: PathBuf,
    /// Uses the key kept on this computer and the lock shared by all windows.
    auto: bool,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    peer: Option<crate::shared::Peer>,
}

pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub(super) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| anyhow!("Vault randomness unavailable"))?;
    Ok(bytes)
}

/// A random password of letters and digits, safe in any shell or form.
pub fn generate_password(length: usize) -> Result<Zeroizing<String>> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    ensure!((12..=128).contains(&length), "Unsupported password length");
    let mut text = Zeroizing::new(String::with_capacity(length));
    while text.len() < length {
        // Skip the bytes that would make some characters more likely.
        let byte = random::<1>()?[0] as usize;
        if byte < 256 / ALPHABET.len() * ALPHABET.len() {
            text.push(ALPHABET[byte % ALPHABET.len()] as char);
        }
    }
    Ok(text)
}

fn derive(password: &str, salt: &[u8]) -> Result<Key> {
    let mut key = Key::default();
    let params = Params::new(64 * 1024, 3, 1, Some(32)).expect("valid Argon2id parameters");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, key.as_mut())
        .map_err(|_| anyhow!("Vault key derivation failed"))?;
    Ok(key)
}

fn seal(key: &Key, aad: &[u8], msg: &[u8]) -> Result<Vec<u8>> {
    let nonce = random::<12>()?;
    let mut blob = nonce.to_vec();
    let cipher = Aes256Gcm::new((&**key).into());
    blob.extend(
        cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { aad, msg })
            .map_err(|_| anyhow!("Vault encryption failed"))?,
    );
    Ok(blob)
}

fn unseal(key: &Key, aad: &[u8], blob: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(blob.len() >= 28, "Invalid Vault record");
    let (nonce, msg) = blob.split_at(12);
    let cipher = Aes256Gcm::new((&**key).into());
    cipher
        .decrypt(Nonce::from_slice(nonce), Payload { aad, msg })
        .map(Zeroizing::new)
        .map_err(|_| anyhow!("Vault authentication failed"))
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn system_key(salt: &[u8], create: bool) -> Result<Key> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let unavailable = |_| anyhow!("System keyring unavailable or locked; check the login session");
    let slot = keyring::Entry::new("deepseek-code-vault", &URL_SAFE_NO_PAD.encode(salt))
        .map_err(unavailable)?;
    if create {
        let key = Zeroizing::new(random::<32>()?);
        slot.set_secret(key.as_ref()).map_err(unavailable)?;
        Ok(key)
    } else {
        let bytes = Zeroizing::new(slot.get_secret().map_err(unavailable)?);
        ensure!(bytes.len() == 32, "Invalid system Vault key");
        let mut key = Key::default();
        key.copy_from_slice(&bytes);
        Ok(key)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn system_key(_: &[u8], _: bool) -> Result<Key> {
    bail!("System keyring unsupported; choose a passphrase")
}

struct Row {
    id: i64,
    entry: Entry,
    values: Fields,
}

#[derive(serde::Deserialize)]
struct LegacyEntry {
    name: String,
    description: String,
    kind: String,
    expires_at: Option<i64>,
}

fn decode(raw: &[u8]) -> Result<(Entry, Fields)> {
    let invalid = || anyhow!("Invalid Vault credential");
    let raw = std::str::from_utf8(raw).map_err(|_| invalid())?;
    let (multi, raw) = match raw.strip_prefix(char::from(MULTI_FIELD)) {
        Some(data) => (true, data),
        None => (false, raw),
    };
    let (metadata, mut payload) = raw.split_once('\0').ok_or_else(invalid)?;
    let entry: Entry = if multi {
        serde_json::from_str(metadata).map_err(|_| invalid())?
    } else {
        let old: LegacyEntry = serde_json::from_str(metadata).map_err(|_| invalid())?;
        let mut fields = Vec::new();
        if let Some(secret) = payload.strip_prefix('\0') {
            payload = secret;
        } else {
            fields.push("username".into());
        }
        fields.push(
            match old.kind.as_str() {
                "basic" | "database" => "password",
                "bearer" | "o_auth" => "token",
                "api_key" => "apikey",
                "ssh_key" => "private_key",
                _ => return Err(invalid()),
            }
            .into(),
        );
        // No old grant, even Auto for a specific endpoint, allows general use.
        Entry {
            name: old.name,
            description: old.description,
            fields,
            enabled: false,
            expires_at: old.expires_at,
        }
    };
    let mut parts = payload.split('\0');
    let mut values = Fields::new();
    for field in &entry.fields {
        let value = parts.next().filter(|s| !s.is_empty()).ok_or_else(invalid)?;
        values.insert(field.clone(), Zeroizing::new(value.to_owned()));
    }
    if parts.next().is_some() || values.is_empty() || values.len() != entry.fields.len() {
        return Err(invalid());
    }
    Ok((entry, values))
}

// No plaintext index: metadata and values are authenticated together.
fn rows(db: &Connection, key: &Key) -> Result<Vec<Row>> {
    let mut stmt = db.prepare("SELECT id, blob FROM credentials")?;
    let mut cursor = stmt.query([])?;
    let mut records = Vec::new();
    while let Some(row) = cursor.next()? {
        let blob: Vec<u8> = row.get(1)?;
        let raw = unseal(key, RECORD, &blob)?;
        let (entry, values) = decode(&raw)?;
        records.push(Row {
            id: row.get(0)?,
            entry,
            values,
        });
    }
    Ok(records)
}

fn log(db: &Connection, key: &Key, name: &str, op: &str, status: &str) -> Result<()> {
    let line = format!("{} {name} {op} {status}", now());
    db.execute(
        "INSERT INTO audit(blob) VALUES (?)",
        [seal(key, AUDIT, line.as_bytes())?],
    )?;
    db.execute(
        "DELETE FROM audit WHERE id <= (SELECT MAX(id)-1000 FROM audit)",
        [],
    )?;
    Ok(())
}

impl Vault {
    /// Whether this data directory has a Vault; opening one would create it.
    pub fn exists(data_dir: &Path) -> bool {
        data_dir.join("vault/credentials.db").is_file()
    }

    pub fn open(data_dir: &Path) -> Result<Self> {
        let root = data_dir.canonicalize()?;
        let dir = root.join("vault");
        let path = dir.join("credentials.db");
        for file in [&dir, &path] {
            if let Ok(meta) = file.symlink_metadata() {
                ensure!(!meta.is_symlink(), "Vault symlinks are not supported");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(
                        meta.mode() & 0o077 == 0,
                        "Vault directory and file must be private (0700/0600)"
                    );
                }
            }
        }
        Ok(Self {
            path,
            auto: false,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            peer: None,
        })
    }

    /// Only for an authorized interactive frontend, never the general CLI or worker.
    pub fn frontend(data_dir: &Path) -> Result<Self> {
        let mut vault = Self::open(data_dir)?;
        if vault.path.is_file() && crate::auto::enabled(&vault.path) && crate::auto::has_window() {
            vault.join_auto()?;
            return Ok(vault);
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if vault.path.is_file()
            && !vault.available_to_frontend()
            && crate::shared::top_level_terminal()
        {
            vault.join_shared();
        }
        Ok(vault)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(super) fn join_shared(&mut self) {
        self.peer = crate::shared::Peer::discover(&self.path);
    }

    #[cfg(test)]
    pub(crate) fn path_for_test(&self) -> &Path {
        &self.path
    }

    fn join_auto(&mut self) -> Result<()> {
        crate::auto::join(&self.path)?;
        self.auto = true;
        Ok(())
    }

    /// Whether this Vault unlocks when dcl starts.
    pub fn unlocks_automatically(&self) -> bool {
        self.auto
    }

    fn master_password_key(&self, passphrase: &str) -> Result<Key> {
        let db = self.db()?;
        let system: bool =
            db.query_row("SELECT system FROM header WHERE id=1", [], |r| r.get(0))?;
        ensure!(!system, "This Vault already uses the system keyring");
        self.load_key(&db, Some(passphrase))
    }

    /// Keeps the key on this computer, readable by this user only. The master
    /// password is asked for again: it decides, not whoever sits at the panel.
    pub fn enable_auto_unlock(&mut self, passphrase: &str) -> Result<()> {
        let key = self.master_password_key(passphrase)?;
        crate::auto::enable(&self.path, &key)?;
        // One lock state for everyone: end the one that the agent shares.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(peer) = self.peer.take().or_else(|| crate::shared::Peer::discover(&self.path)) {
            let _ = peer.lock();
        }
        KEYS.lock().unwrap().remove(&self.path);
        self.join_auto()
    }

    /// Deletes the kept key. Every window needs the master password again.
    pub fn disable_auto_unlock(&mut self) -> Result<()> {
        crate::auto::disable(&self.path)?;
        self.auto = false;
        Ok(())
    }

    pub fn is_peer(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        return self.peer.is_some();
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        false
    }

    pub fn can_manage(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(peer) = &self.peer {
            return peer.can_manage();
        }
        true
    }

    /// Authorize just this panel. Never cache the derived key in the frontend
    /// or give a later connection from the same process automatic edit rights.
    pub fn authorize_management(&mut self, passphrase: &str) -> Result<()> {
        if self.can_manage() {
            return Ok(());
        }
        let key = self.master_password_key(passphrase)?;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(peer) = &mut self.peer {
            ensure!(peer.available(), "Vault locked; reopen /vault");
            let scope = [peer.id.as_slice(), &std::process::id().to_be_bytes()].concat();
            peer.proof = Some(Zeroizing::new(seal(&key, MANAGEMENT, &scope)?));
        }
        drop(key);
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(super) fn check_management_proof(
        &self,
        id: &[u8; 16],
        pid: u32,
        proof: &[u8],
    ) -> Result<()> {
        let scope = unseal(&self.key(&self.db()?)?, MANAGEMENT, proof)?;
        ensure!(scope.as_slice() == [id.as_slice(), &pid.to_be_bytes()].concat());
        Ok(())
    }

    /// Hand off only a passphrase-derived key. Even the original REPL must go
    /// through the agent so locking it revokes every shared frontend at once.
    pub fn share_frontend(&mut self) -> Result<()> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if !self.is_peer()
            && !self.auto
            && self.state()? == State::Unlocked
            && crate::shared::top_level_terminal()
        {
            let system: bool =
                self.db()?
                    .query_row("SELECT system FROM header WHERE id=1", [], |r| r.get(0))?;
            if !system {
                self.start_agent()?;
            }
        }
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(super) fn start_agent(&mut self) -> Result<()> {
        let key = {
            let mut keys = KEYS.lock().unwrap();
            let cached = keys.get_mut(&self.path).context("Vault locked")?;
            let key = cached.clone().context("Vault locked")?;
            *cached = None; // Drop and zeroize the REPL's cached copy in place.
            key
        };
        // Two terminals may both have been at the password prompt. Join the
        // winner rather than retaining an independent unlock in the loser.
        self.peer = Some(
            crate::shared::agent::start(&self.path, key)
                .or_else(|err| crate::shared::Peer::discover(&self.path).ok_or(err))?,
        );
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(super) fn accept_agent_key(&self, key: Key) -> Result<()> {
        let (salt, verifier): (Vec<u8>, Vec<u8>) = self.db()?.query_row(
            "SELECT salt,verifier FROM header WHERE id=1 AND system=0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        ensure!(salt.len() == 16 && *unseal(&key, CHECK, &verifier)? == salt);
        KEYS.lock().unwrap().insert(self.path.clone(), Some(key));
        Ok(())
    }

    pub fn lock_frontend(&self) -> Result<()> {
        if self.auto {
            return crate::auto::lock(&self.path);
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(peer) = &self.peer {
            return peer.lock();
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if crate::shared::top_level_terminal() {
            if let Some(peer) = crate::shared::Peer::discover(&self.path) {
                let result = peer.lock();
                self.lock();
                return result;
            }
        }
        self.lock();
        Ok(())
    }

    fn db(&self) -> Result<Connection> {
        let db = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .context("Vault unavailable; open /vault in a local terminal")?;
        db.execute_batch("PRAGMA trusted_schema=OFF;")?;
        Ok(db)
    }

    /// Decide which host can own the next turn without prompting the OS keyring.
    pub fn available_to_frontend(&self) -> bool {
        if self.is_peer() {
            return self.state().is_ok_and(|s| s == State::Unlocked);
        }
        if !self.path.is_file() {
            return false;
        }
        if self.auto {
            return self.state().is_ok_and(|s| s == State::Unlocked);
        }
        if let Some(key) = KEYS.lock().unwrap().get(&self.path) {
            return key.is_some();
        }
        self.db()
            .and_then(|db| {
                Ok(db.query_row("SELECT system FROM header WHERE id=1", [], |r| r.get(0))?)
            })
            .unwrap_or(false)
    }

    fn local_lock(&self, db: &Connection) -> Result<bool> {
        if self.auto {
            return Ok(crate::auto::locked(&self.path) || !crate::auto::enabled(&self.path));
        }
        let system: bool =
            db.query_row("SELECT system FROM header WHERE id=1", [], |r| r.get(0))?;
        Ok(match KEYS.lock().unwrap().get(&self.path) {
            Some(key) => key.is_none(),
            None => !system,
        })
    }

    /// Positive evidence only: never fetch a system key, read entries, or
    /// interpret an unavailable peer or database as a locked local Vault.
    pub fn is_locally_locked(&self) -> bool {
        !self.is_peer()
            && self
                .db()
                .and_then(|db| self.local_lock(&db))
                .unwrap_or(false)
    }

    pub fn state(&self) -> Result<State> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(peer) = &self.peer {
            return Ok(if peer.available() {
                State::Unlocked
            } else {
                State::Locked
            });
        }
        if !self.path.try_exists()? {
            return Ok(State::New);
        }
        let db = self.db()?;
        if self.local_lock(&db)? {
            return Ok(State::Locked);
        }
        self.key(&db)?;
        Ok(State::Unlocked)
    }

    pub fn initialize(&self, passphrase: Option<&str>) -> Result<()> {
        if let Some(password) = passphrase {
            ensure!(
                password.trim().chars().count() >= 12,
                "Use at least 12 characters for the Vault passphrase"
            );
        }
        let dir = self.path.parent().unwrap();
        let mut builder = fs::DirBuilder::new();
        let mut options = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            builder.mode(0o700);
            options.mode(0o600);
        }
        if !dir.try_exists()? {
            builder.create(dir)?;
        }
        options
            .write(true)
            .create_new(true)
            .open(&self.path)
            .context("Cannot create Vault; an existing Vault is never overwritten")?;
        let result = self.create_db(passphrase);
        if result.is_err() {
            let _ = fs::remove_file(&self.path);
        }
        result
    }

    fn create_db(&self, passphrase: Option<&str>) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        tx.execute_batch("CREATE TABLE header(id INTEGER PRIMARY KEY CHECK(id=1), system INTEGER NOT NULL, salt BLOB NOT NULL, verifier BLOB NOT NULL);
            CREATE TABLE credentials(id INTEGER PRIMARY KEY, blob BLOB NOT NULL);
            CREATE TABLE audit(id INTEGER PRIMARY KEY, blob BLOB NOT NULL);")?;
        let salt = random::<16>()?;
        let key = match passphrase {
            Some(password) => derive(password, &salt)?,
            None => system_key(&salt, true)?,
        };
        let verifier = seal(&key, CHECK, &salt)?;
        tx.execute(
            "INSERT INTO header VALUES(1,?,?,?)",
            params![passphrase.is_none(), salt.as_slice(), verifier],
        )?;
        tx.commit()?;
        KEYS.lock().unwrap().insert(self.path.clone(), Some(key));
        Ok(())
    }

    fn load_key(&self, db: &Connection, passphrase: Option<&str>) -> Result<Key> {
        let (system, salt, verifier): (bool, Vec<u8>, Vec<u8>) = db.query_row(
            "SELECT system,salt,verifier FROM header WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        ensure!(salt.len() == 16, "Invalid Vault header");
        let key = if system {
            system_key(&salt, false)?
        } else if let Some(password) = passphrase {
            derive(password, &salt)?
        } else if self.auto {
            crate::auto::key(&self.path)?
        } else {
            bail!("Vault locked. Unlock in the local /vault panel, not in chat.");
        };
        ensure!(
            *unseal(&key, CHECK, &verifier)? == salt,
            "Invalid Vault header"
        );
        Ok(key)
    }

    fn key(&self, db: &Connection) -> Result<Key> {
        if self.auto {
            return self.load_key(db, None);
        }
        let mut keys = KEYS.lock().unwrap();
        if let Some(cached) = keys.get(&self.path) {
            return cached.clone().context("Vault locked; use /vault locally");
        }
        let key = self.load_key(db, None)?;
        keys.insert(self.path.clone(), Some(key.clone()));
        Ok(key)
    }

    pub fn unlock(&self, passphrase: &str) -> Result<()> {
        ensure!(!self.is_peer(), "Reopen /vault to unlock locally");
        let key = self.load_key(&self.db()?, Some(passphrase))?;
        if self.auto {
            // Another window may have turned it off since this one opened.
            ensure!(crate::auto::enabled(&self.path), "Reopen /vault to unlock locally");
            return crate::auto::unlock(&self.path);
        }
        KEYS.lock().unwrap().insert(self.path.clone(), Some(key));
        Ok(())
    }

    pub fn lock(&self) {
        if self.auto {
            let _ = crate::auto::lock(&self.path);
            return;
        }
        KEYS.lock().unwrap().insert(self.path.clone(), None);
    }

    pub fn list(&self) -> Result<Vec<Entry>> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(peer) = &self.peer {
            return peer.list();
        }
        let db = self.db()?;
        let mut entries: Vec<_> = rows(&db, &self.key(&db)?)?
            .into_iter()
            .map(|r| r.entry)
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    pub fn save(&self, entry: &Entry, values: &Fields) -> Result<()> {
        self.save_from(None, entry, values)
    }

    /// Append one field without granting permission to replace or enable anything.
    pub fn insert_field(&self, name: &str, field: &str, value: Zeroizing<String>) -> Result<()> {
        ensure!(valid_name(name) && valid_name(field), "Invalid Vault name");
        ensure!(valid_value(&value), "Invalid Vault field value");
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(peer) = &self.peer {
            return peer.insert_field(name, field, value);
        }
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let key = self.key(&tx)?;
        let old = rows(&tx, &key)?.into_iter().find(|r| r.entry.name == name);
        let mut entry = if let Some(row) = &old {
            if !row.entry.enabled
                || row.entry.expires_at.is_some_and(|t| t <= now())
                || row.values.contains_key(field)
            {
                log(&tx, &key, name, "insert", "denied")?;
                tx.commit()?;
                bail!(crate::FIELD_TAKEN);
            }
            row.entry.clone()
        } else {
            Entry {
                name: name.into(),
                ..Entry::default()
            }
        };
        entry.fields.push(field.into());
        let values = Fields::from([(field.into(), value)]);
        Self::write_record(&tx, &key, &entry, &values, old)?;
        drop(values);
        log(&tx, &key, name, "insert", "saved")?;
        // Serialize commit with local lock, even for an in-flight frontend request.
        let keys = KEYS.lock().unwrap();
        let open = if self.auto {
            // The windows share a lock file; the key is never cached here.
            !crate::auto::locked(&self.path)
        } else {
            keys.get(&self.path).and_then(Option::as_ref).is_some()
        };
        ensure!(open, "Vault locked; use /vault locally");
        tx.commit()?;
        Ok(())
    }

    /// With an original name, update that existing record, never another entry.
    pub fn save_from(
        &self,
        original_name: Option<&str>,
        entry: &Entry,
        values: &Fields,
    ) -> Result<()> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(peer) = &self.peer {
            return peer.save(original_name, entry, values);
        }
        let mut db = self.db()?;
        let key = self.key(&db)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let records = rows(&tx, &key)?;
        let source = original_name.unwrap_or(&entry.name);
        let renaming = source != entry.name;
        if renaming {
            ensure!(
                !records.iter().any(|r| r.entry.name == entry.name),
                "Credential name already used"
            );
        }
        let old = records.into_iter().find(|r| r.entry.name == source);
        ensure!(
            original_name.is_none() || old.is_some(),
            "Credential not found"
        );
        let action = if renaming {
            "rename"
        } else if old.is_some() {
            "update"
        } else {
            "add"
        };
        Self::write_record(&tx, &key, entry, values, old)?;
        log(&tx, &key, &entry.name, action, "saved")?;
        tx.commit()?;
        Ok(())
    }

    fn write_record(
        tx: &rusqlite::Transaction<'_>,
        key: &Key,
        entry: &Entry,
        values: &Fields,
        old: Option<Row>,
    ) -> Result<()> {
        ensure!(
            valid_name(&entry.name),
            "Use a 1-64 character Vault name (letters, numbers, ., _, -)"
        );
        ensure!(
            entry.description.chars().count() <= 256
                && !entry.description.chars().any(char::is_control),
            "Invalid credential description"
        );
        let mut names = HashSet::new();
        ensure!(
            !entry.fields.is_empty()
                && entry
                    .fields
                    .iter()
                    .all(|s| valid_name(s) && names.insert(s))
                && values.keys().all(|s| names.contains(s)),
            "Invalid, duplicate or missing Vault field name"
        );
        let mut fields = Vec::with_capacity(entry.fields.len());
        for name in &entry.fields {
            let value = values
                .get(name)
                .or_else(|| old.as_ref()?.values.get(name))
                .context("Enter a value for every new Vault field")?;
            ensure!(valid_value(value), "Invalid Vault field value");
            fields.push(value.as_bytes());
        }
        let mut data = Zeroizing::new(vec![MULTI_FIELD]);
        serde_json::to_writer(&mut *data, entry)?;
        // Reserve before appending plaintext so reallocation cannot leave copies.
        data.reserve(fields.iter().map(|v| v.len() + 1).sum());
        for value in fields {
            data.push(0);
            data.extend_from_slice(value);
        }
        let blob = seal(key, RECORD, &data)?;
        drop(data);
        tx.execute(
            "INSERT OR REPLACE INTO credentials(id,blob) VALUES(?,?)",
            params![old.as_ref().map(|r| r.id), blob],
        )?;
        Ok(())
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(peer) = &self.peer {
            return peer.delete(name);
        }
        let mut db = self.db()?;
        let key = self.key(&db)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = rows(&tx, &key)?
            .into_iter()
            .find(|r| r.entry.name == name)
            .context("Credential not found")?;
        tx.execute("DELETE FROM credentials WHERE id=?", [row.id])?;
        log(&tx, &key, name, "delete", "removed")?;
        tx.commit()?;
        Ok(())
    }

    pub fn audit(&self) -> Result<Vec<String>> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(peer) = &self.peer {
            return peer.audit();
        }
        let db = self.db()?;
        let key = self.key(&db)?;
        let mut stmt = db.prepare("SELECT blob FROM audit ORDER BY id DESC")?;
        let mut cursor = stmt.query([])?;
        let mut lines = Vec::new();
        while let Some(row) = cursor.next()? {
            let data = unseal(&key, AUDIT, &row.get::<_, Vec<u8>>(0)?)?;
            lines.push(std::str::from_utf8(&data)?.to_owned());
        }
        Ok(lines)
    }

    /// The value of an enabled, unexpired field. Logged as a use.
    pub fn resolve_field(&self, name: &str, field: &str) -> Result<Zeroizing<String>> {
        ensure!(valid_name(name) && valid_name(field), "Invalid Vault name");
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(peer) = &self.peer {
            return peer.resolve(name, field);
        }
        let mut db = self.db()?;
        let key = self.key(&db)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = rows(&tx, &key)?.into_iter().find(|r| r.entry.name == name);
        // Do not copy an arbitrary unknown reference into the audit trail.
        let audit_name = if row.is_some() { name } else { "<unknown>" };
        let result = match row {
            None => Err(anyhow!("Credential not found")),
            Some(r) if !r.entry.enabled => Err(anyhow!("Credential disabled")),
            Some(r) if r.entry.expires_at.is_some_and(|t| t <= now()) => {
                Err(anyhow!("Credential expired"))
            }
            Some(mut r) => r.values.remove(field).context("Vault field not found"),
        };
        let status = if result.is_ok() { "resolved" } else { "denied" };
        log(&tx, &key, audit_name, "use", status)?;
        tx.commit()?;
        result
    }
}

#[test]
fn legacy_grants_require_explicit_enablement() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some("isolated-test-passphrase"))?;
    let db = vault.db()?;
    let key = vault.key(&db)?;
    let cases = [
        ("basic", "deny", "user", "password"),
        ("api_key", "ask", "", "apikey"),
        ("bearer", "auto", "", "token"),
        ("o_auth", "auto", "", "token"),
        ("ssh_key", "auto", "user", "private_key"),
        ("database", "auto", "user", "password"),
    ];
    for (kind, policy, username, _) in cases {
        let storage_only = matches!(kind, "database" | "ssh_key");
        let metadata = serde_json::json!({
            "name": kind, "description": "legacy", "kind": kind, "policy": policy,
            "target": if storage_only { "" } else { "https://example.org/api" },
            "operations": if storage_only { vec![] } else { vec!["GET"] },
            "expires_at": i64::MAX,
        });
        let raw = format!("{metadata}\0{username}\0fixture");
        db.execute(
            "INSERT INTO credentials(blob) VALUES (?)",
            [seal(&key, b"credential/v1", raw.as_bytes())?],
        )?;
    }
    let entries = vault.list()?;
    assert_eq!(entries.len(), cases.len());
    for (kind, _, username, field) in cases {
        let mut entry = entries.iter().find(|e| e.name == kind).unwrap().clone();
        assert!(!entry.enabled);
        assert_eq!(entry.expires_at, Some(i64::MAX));
        assert!(vault.resolve_field(kind, field).is_err());
        entry.enabled = true;
        vault.save(&entry, &Fields::new())?;
        assert_eq!(vault.resolve_field(kind, field)?.as_str(), "fixture");
        if username.is_empty() {
            assert!(!entry.fields.iter().any(|key| key == "username"));
        } else {
            assert_eq!(vault.resolve_field(kind, "username")?.as_str(), username);
        }
    }
    Ok(())
}
