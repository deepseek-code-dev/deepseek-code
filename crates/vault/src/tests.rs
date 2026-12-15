use super::*;
use tempfile::tempdir;

const PASSWORD: &str = "isolated-test-passphrase";
const SECRET: &str = "credential-fixture-secret";
const USER: &str = "credential-fixture-user";
const URL: &str = "https://service.example/status";

fn example() -> Entry {
    Entry {
        name: "test-alias".into(),
        target: URL.into(),
        operations: vec!["GET".into()],
        kind: Kind::Basic,
        ..Entry::default()
    }
}

fn get() -> Action {
    Action::Request {
        method: "GET".into(),
        url: URL.into(),
        body: None,
    }
}

#[test]
fn encrypted_persistence_lock_wrong_password_and_audit() -> Result<()> {
    let root = tempdir()?;
    let path = root.path().join("vault/credentials.db");
    let vault = Vault::open(root.path())?;
    assert_eq!(vault.state()?, State::New);
    assert!(vault.list().is_err());
    assert!(vault.initialize(Some("short")).is_err());
    assert!(!path.exists());
    vault.initialize(Some(PASSWORD))?;
    assert!(vault.initialize(Some(PASSWORD)).is_err());
    let mut entry = example();
    vault.save(&entry, Some(USER), Some(SECRET))?;
    entry.description = "internal-health-check".into();
    vault.save(&entry, None, None)?;
    let permit = vault.prepare(&entry.name, get())?;
    let second = Vault::open(root.path())?;
    second.lock();
    assert_eq!(vault.state()?, State::Locked);
    assert!(vault.recheck(&permit).is_err());
    assert!(second.unlock("not the password").is_err());
    assert!(vault.list().is_err());
    second.unlock(PASSWORD)?;
    assert_eq!(vault.state()?, State::Unlocked);
    assert_eq!(second.list()?, [entry.clone()]);
    let actual = vault.recheck(&vault.prepare(&entry.name, get())?)?;
    assert!(actual.username.as_str() == USER && actual.value.as_str() == SECRET);
    let metadata = serde_json::to_string(&second.list()?)?;
    second.delete(&entry.name)?;
    assert!(second.list()?.is_empty());
    let audit = vault.audit()?.join(" ");
    assert!(audit.contains("test-alias delete removed"));
    for text in [PASSWORD, USER, SECRET] {
        assert!(!metadata.contains(text) && !audit.contains(text));
    }
    let bytes = std::fs::read(&path)?;
    for text in [PASSWORD, USER, SECRET, URL, &entry.name, &entry.description] {
        assert!(!bytes.windows(text.len()).any(|w| w == text.as_bytes()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(path.metadata()?.mode() & 0o777, 0o600);
        assert_eq!(path.parent().unwrap().metadata()?.mode() & 0o777, 0o700);
    }
    Ok(())
}

#[tokio::test]
async fn scope_approval_revocation_and_expiry_fail_closed() -> Result<()> {
    let dir = tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some(PASSWORD))?;
    let mut entry = example();
    vault.save(&entry, Some(USER), Some(SECRET))?;
    assert!(!vault.prepare(&entry.name, get())?.needs_approval());
    let injected = Action::Request {
        method: SECRET.into(),
        url: URL.into(),
        body: None,
    };
    assert!(vault.prepare(&entry.name, injected).is_err());
    assert!(!vault.audit()?.join("").contains(SECRET));
    entry.target = "https://other.example/".into();
    assert!(vault.save(&entry, None, None).is_err());
    entry.target = URL.into();
    entry.policy = Policy::Ask;
    vault.save(&entry, None, None)?;
    let ask = vault.prepare(&entry.name, get())?;
    assert!(ask.needs_approval());
    assert!(ask.execute(false).await.is_err());
    let stale = vault.prepare(&entry.name, get())?;
    vault.save(&entry, None, Some("rotated"))?;
    assert!(stale
        .execute(true)
        .await
        .unwrap_err()
        .to_string()
        .contains("changed"));
    entry.policy = Policy::Deny;
    vault.save(&entry, None, None)?;
    assert!(vault.prepare(&entry.name, get()).is_err());
    entry.policy = Policy::Auto;
    entry.expires_at = Some(storage::now());
    vault.save(&entry, None, None)?;
    assert!(vault.prepare(&entry.name, get()).is_err());
    assert!(!vault.audit()?.join("").contains("started"));
    Ok(())
}

#[test]
fn detects_ciphertext_changes_and_isolates_directories() -> Result<()> {
    let dir = tempdir()?;
    let second = tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some(PASSWORD))?;
    vault.save(&example(), Some(USER), Some(SECRET))?;
    let path = dir.path().join("vault/credentials.db");
    let other = second.path().join("vault");
    std::fs::create_dir(&other)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o700))?;
    }
    std::fs::copy(&path, other.join("credentials.db"))?;
    assert_eq!(Vault::open(second.path())?.state()?, State::Locked);
    let db = rusqlite::Connection::open(path)?;
    db.execute("UPDATE credentials SET blob = zeroblob(length(blob))", [])?;
    assert!(vault.list().is_err());
    assert!(vault.prepare("test-alias", get()).is_err());
    Ok(())
}
