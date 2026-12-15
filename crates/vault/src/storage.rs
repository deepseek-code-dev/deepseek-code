use super::{authorize, transport, Action, Entry, Kind, Permit, Secret, Zeroizing};
use aes_gcm::{
    aead::{rand_core::RngCore, Aead, OsRng, Payload},
    Aes256Gcm, KeyInit, Nonce,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

type Key = Zeroizing<[u8; 32]>;
// None means explicitly locked. Never hand keys to a worker or persist an unlock.
static KEYS: LazyLock<Mutex<HashMap<PathBuf, Option<Key>>>> = LazyLock::new(Default::default);
const CHECK: &[u8] = b"deepseek-code-vault/v1";
const RECORD: &[u8] = b"credential/v1";
const AUDIT: &[u8] = b"audit/v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    New,
    Locked,
    Unlocked,
}

#[derive(Clone)]
pub struct Vault {
    path: PathBuf,
}

pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| anyhow!("Vault randomness unavailable"))?;
    Ok(bytes)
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
    revision: Vec<u8>,
    entry: Entry,
    secret: Secret,
}

// No plaintext index: names, policy and destination are authenticated together
// with the secret. The small local list is scanned only on explicit Vault use.
fn rows(db: &Connection, key: &Key) -> Result<Vec<Row>> {
    let mut stmt = db.prepare("SELECT id, blob FROM credentials")?;
    let mut cursor = stmt.query([])?;
    let mut records = Vec::new();
    while let Some(row) = cursor.next()? {
        let blob: Vec<u8> = row.get(1)?;
        let raw = unseal(key, RECORD, &blob)?;
        let mut fields = raw.splitn(3, |v| *v == 0);
        let invalid = || anyhow!("Invalid Vault credential");
        let entry =
            serde_json::from_slice(fields.next().ok_or_else(invalid)?).map_err(|_| invalid())?;
        let mut field = || -> Result<_> {
            let value =
                std::str::from_utf8(fields.next().ok_or_else(invalid)?).map_err(|_| invalid())?;
            Ok(Zeroizing::new(value.to_owned()))
        };
        records.push(Row {
            id: row.get(0)?,
            revision: blob[..12].to_vec(),
            entry,
            secret: Secret {
                username: field()?,
                value: field()?,
            },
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
        Ok(Self { path })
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
        if !self.path.is_file() {
            return false;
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

    pub fn state(&self) -> Result<State> {
        if !self.path.try_exists()? {
            return Ok(State::New);
        }
        let db = self.db()?;
        let system: bool =
            db.query_row("SELECT system FROM header WHERE id=1", [], |r| r.get(0))?;
        match KEYS.lock().unwrap().get(&self.path) {
            Some(None) => return Ok(State::Locked),
            None if !system => return Ok(State::Locked),
            _ => {}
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
        let mut keys = KEYS.lock().unwrap();
        if let Some(cached) = keys.get(&self.path) {
            return cached.clone().context("Vault locked; use /vault locally");
        }
        let key = self.load_key(db, None)?;
        keys.insert(self.path.clone(), Some(key.clone()));
        Ok(key)
    }

    pub fn unlock(&self, passphrase: &str) -> Result<()> {
        let key = self.load_key(&self.db()?, Some(passphrase))?;
        KEYS.lock().unwrap().insert(self.path.clone(), Some(key));
        Ok(())
    }

    pub fn lock(&self) {
        KEYS.lock().unwrap().insert(self.path.clone(), None);
    }

    pub fn list(&self) -> Result<Vec<Entry>> {
        let db = self.db()?;
        let mut entries: Vec<_> = rows(&db, &self.key(&db)?)?
            .into_iter()
            .map(|r| r.entry)
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    pub fn save(&self, entry: &Entry, username: Option<&str>, secret: Option<&str>) -> Result<()> {
        ensure!(
            (1..=64).contains(&entry.name.len())
                && entry
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "Use a 1-64 character Vault name (letters, numbers, ., _, -)"
        );
        ensure!(
            entry.description.chars().count() <= 256
                && !entry.description.chars().any(char::is_control),
            "Invalid credential description"
        );
        transport::validate(entry)?;
        let mut db = self.db()?;
        let key = self.key(&db)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = rows(&tx, &key)?
            .into_iter()
            .find(|r| r.entry.name == entry.name);
        let prior = old
            .as_ref()
            .filter(|r| r.entry.target == entry.target && r.entry.kind == entry.kind);
        let username = username
            .or_else(|| prior.map(|r| r.secret.username.as_str()))
            .unwrap_or("");
        let secret = secret
            .or_else(|| prior.map(|r| r.secret.value.as_str()))
            .unwrap_or("");
        ensure!(
            !secret.is_empty() && secret.len() <= 65536 && !secret.contains('\0'),
            "Enter a secret when adding or changing destination/type"
        );
        ensure!(
            username.len() <= 1024 && !username.chars().any(char::is_control),
            "Invalid username"
        );
        if entry.kind == Kind::Basic {
            ensure!(
                !username.is_empty() && !username.contains(':'),
                "Basic requires a username without ':'"
            );
        }
        let mut data = Zeroizing::new(serde_json::to_vec(entry)?);
        data.reserve(username.len() + secret.len() + 2);
        data.push(0);
        data.extend_from_slice(username.as_bytes());
        data.push(0);
        data.extend_from_slice(secret.as_bytes());
        let blob = seal(&key, RECORD, &data)?;
        tx.execute(
            "INSERT OR REPLACE INTO credentials(id,blob) VALUES(?,?)",
            params![old.as_ref().map(|r| r.id), blob],
        )?;
        log(
            &tx,
            &key,
            &entry.name,
            if old.is_some() { "update" } else { "add" },
            "saved",
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete(&self, name: &str) -> Result<()> {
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

    pub(super) fn record(&self, name: &str, op: &str, status: &str) -> Result<()> {
        let db = self.db()?;
        log(&db, &self.key(&db)?, name, op, status)
    }

    fn lookup(&self, name: &str) -> Result<Row> {
        let db = self.db()?;
        rows(&db, &self.key(&db)?)?
            .into_iter()
            .find(|r| r.entry.name == name)
            .context("Credential not found")
    }

    pub fn prepare(&self, name: &str, action: Action) -> Result<Permit> {
        let row = self.lookup(name)?;
        if let Err(err) = authorize(&row.entry, &action) {
            // Never log an unvalidated model-supplied URL, operation or body.
            self.record(name, "use", "denied")?;
            return Err(err);
        }
        Ok(Permit {
            vault: self.clone(),
            entry: row.entry,
            revision: row.revision,
            action,
        })
    }

    pub(super) fn recheck(&self, permit: &Permit) -> Result<Secret> {
        let row = self.lookup(&permit.entry.name)?;
        ensure!(
            row.revision == permit.revision,
            "Credential changed; request a new approval"
        );
        authorize(&row.entry, &permit.action)?;
        self.record(&row.entry.name, permit.action.operation(), "started")?;
        Ok(row.secret)
    }
}
