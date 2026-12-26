use super::*;
use anyhow::Result;
use tempfile::tempdir;

const PASSWORD: &str = "isolated-test-passphrase";
const SECRET: &str = "credential-fixture-secret";
const USER: &str = "credential-fixture-user";

fn example() -> Entry {
    Entry {
        name: "test-alias".into(),
        fields: vec!["username".into(), "password".into()],
        ..Entry::default()
    }
}

fn values() -> Fields {
    Fields::from([
        ("username".into(), Zeroizing::new(USER.into())),
        ("password".into(), Zeroizing::new(SECRET.into())),
    ])
}

#[test]
fn exact_reference_never_interpolates_or_caches_authorization() -> Result<()> {
    let root = tempdir()?;
    let vault = Vault::open(root.path())?;
    vault.initialize(Some(PASSWORD))?;
    let mut entry = example();
    vault.save(&entry, &values())?;
    let refs = References::new(vault.clone());
    let reference = "vault://test-alias/password";
    for bad in [
        "password",
        "prefix vault://test-alias/password",
        "vault://test-alias/password/extra",
        "vault://test-alias/password ",
    ] {
        assert!(refs.resolve_exact(bad).is_err());
    }
    assert!(refs.resolve_exact(reference)?.as_str() == SECRET);
    entry.enabled = false;
    vault.save(&entry, &Fields::new())?;
    assert!(refs.resolve_exact(reference).is_err());
    entry.enabled = true;
    vault.save(&entry, &Fields::new())?;
    assert!(refs.resolve_exact(reference).is_ok());
    vault.lock();
    assert!(refs.resolve_exact(reference).is_err());
    Ok(())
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
    vault.save(&entry, &values())?;
    entry.description = "internal-health-check".into();
    vault.save(&entry, &Fields::new())?;
    let second = Vault::open(root.path())?;
    second.lock();
    assert_eq!(vault.state()?, State::Locked);
    assert!(vault.resolve_field(&entry.name, "username").is_err());
    assert!(!second.available_to_frontend());
    assert!(second.unlock("not the password").is_err());
    assert!(vault.list().is_err());
    second.unlock(PASSWORD)?;
    assert_eq!(vault.state()?, State::Unlocked);
    assert!(second.available_to_frontend());
    assert_eq!(second.list()?, [entry.clone()]);
    assert!(vault.resolve_field(&entry.name, "username")?.as_str() == USER);
    assert!(vault.resolve_field(&entry.name, "password")?.as_str() == SECRET);
    let metadata = serde_json::to_string(&second.list()?)?;
    second.delete(&entry.name)?;
    assert!(second.list()?.is_empty());
    let audit = vault.audit()?.join(" ");
    assert!(audit.contains("test-alias delete removed"));
    assert!(audit.contains("test-alias use resolved"));
    for text in [PASSWORD, USER, SECRET] {
        assert!(!metadata.contains(text) && !audit.contains(text));
    }
    let bytes = std::fs::read(&path)?;
    for text in [
        PASSWORD,
        USER,
        SECRET,
        "username",
        &entry.name,
        &entry.description,
    ] {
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

#[test]
fn disabled_expired_and_unknown_references_fail_closed() -> Result<()> {
    let dir = tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some(PASSWORD))?;
    let mut entry = example();
    entry.enabled = false;
    vault.save(&entry, &values())?;
    assert!(vault.resolve_field(&entry.name, "password").is_err());
    entry.enabled = true;
    entry.expires_at = Some(storage::now());
    vault.save(&entry, &Fields::new())?;
    assert!(vault.resolve_field(&entry.name, "password").is_err());
    assert!(vault.resolve_field(SECRET, "password").is_err());
    let audit = vault.audit()?.join(" ");
    assert_eq!(audit.matches("test-alias use denied").count(), 2);
    assert!(!audit.contains(SECRET));
    Ok(())
}

#[test]
fn insert_field_only_appends_and_audits_without_values() -> Result<()> {
    let dir = tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some(PASSWORD))?;
    let insert = |name: &str, field: &str, value: &str| {
        vault.insert_field(name, field, Zeroizing::new(value.into()))
    };
    assert!(insert("../bad", "token", SECRET).is_err());
    assert!(insert("demo", "bad/field", SECRET).is_err());
    for bad in ["", "a\0b", &"a".repeat(65537)] {
        assert!(insert("demo", "token", bad).is_err());
    }
    assert!(vault.list()?.is_empty());
    insert("demo", "token", SECRET)?;
    let mut entry = vault.list()?.remove(0);
    assert!(entry.enabled && entry.description.is_empty() && entry.expires_at.is_none());
    entry.description = "preserve".into();
    entry.expires_at = Some(i64::MAX);
    vault.save(&entry, &Fields::new())?;
    insert("demo", "username", USER)?;
    entry.fields.push("username".into());
    let err = insert("demo", "token", USER).unwrap_err();
    assert!(!format!("{err:#}").contains(USER));
    assert_eq!(vault.list()?, [entry.clone()]);
    assert_eq!(vault.resolve_field("demo", "token")?.as_str(), SECRET);
    assert_eq!(vault.resolve_field("demo", "username")?.as_str(), USER);
    entry.enabled = false;
    vault.save(&entry, &Fields::new())?;
    assert!(insert("demo", "other", SECRET).is_err());
    entry.enabled = true;
    entry.expires_at = Some(storage::now());
    vault.save(&entry, &Fields::new())?;
    assert!(insert("demo", "other", SECRET).is_err());
    assert_eq!(vault.list()?, [entry]);
    let audit = vault.audit()?.join(" ");
    assert_eq!(audit.matches("demo insert saved").count(), 2);
    assert_eq!(audit.matches("demo insert denied").count(), 3);
    for value in [SECRET, USER] {
        assert!(!audit.contains(value));
        assert!(!serde_json::to_string(&vault.list()?)?.contains(value));
    }
    vault.lock();
    assert!(insert("new", "token", SECRET).is_err());
    Ok(())
}

#[test]
fn concurrent_insert_field_merges_different_fields_and_rejects_duplicates() -> Result<()> {
    let dir = tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some(PASSWORD))?;
    let start = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        let workers = ["a", "b", "c", "a"].map(|field| {
            let vault = &vault;
            let start = &start;
            scope.spawn(move || {
                start.wait();
                vault.insert_field("demo", field, Zeroizing::new(SECRET.into()))
            })
        });
        let results = workers.map(|worker| worker.join().unwrap().is_ok());
        assert!(results[1] && results[2] && results[0] != results[3]);
    });
    for field in ["a", "b", "c"] {
        assert_eq!(vault.resolve_field("demo", field)?.as_str(), SECRET);
    }
    Ok(())
}

#[test]
fn save_preserves_values_by_name_and_removes_omitted_fields() -> Result<()> {
    let dir = tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some(PASSWORD))?;
    let mut entry = example();
    vault.save(&entry, &values())?;
    entry.fields.reverse();
    entry.fields.push("token".into());
    assert!(vault.save(&entry, &Fields::new()).is_err());
    let changes = Fields::from([
        ("password".into(), Zeroizing::new("rotated".into())),
        ("token".into(), Zeroizing::new("多行\n密钥".into())),
    ]);
    vault.save(&entry, &changes)?;
    assert_eq!(vault.resolve_field(&entry.name, "username")?.as_str(), USER);
    assert_eq!(
        vault.resolve_field(&entry.name, "password")?.as_str(),
        "rotated"
    );
    assert_eq!(
        vault.resolve_field(&entry.name, "token")?.as_str(),
        "多行\n密钥"
    );
    entry.fields.pop();
    vault.save(&entry, &Fields::new())?;
    assert!(vault.resolve_field(&entry.name, "token").is_err());
    assert!(vault.audit()?[0].contains("test-alias use denied"));
    entry.fields.push("token".into());
    assert!(vault.save(&entry, &Fields::new()).is_err());
    Ok(())
}

#[test]
fn rename_preserves_encrypted_values_and_rejects_missing_or_taken_names() -> Result<()> {
    let dir = tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some(PASSWORD))?;
    let mut entry = example();
    entry.name = "cloudfalre".into();
    entry.description = "account".into();
    entry.expires_at = Some(i64::MAX);
    vault.save(&entry, &values())?;
    let original = entry.name.clone();
    entry.name = "cloudflare".into();
    assert!(vault.save_from(Some("missing"), &entry, &values()).is_err());
    let mut other = values();
    other.insert("password".into(), Zeroizing::new("other".into()));
    vault.save(&entry, &other)?;
    assert!(vault.save_from(Some(&original), &entry, &values()).is_err());
    assert_eq!(
        vault.resolve_field(&entry.name, "password")?.as_str(),
        "other"
    );
    assert_eq!(vault.resolve_field(&original, "password")?.as_str(), SECRET);
    vault.delete(&entry.name)?;
    vault.save_from(Some(&original), &entry, &Fields::new())?;
    assert!(vault.audit()?[0].contains("cloudflare rename saved"));
    vault.lock();
    let reopened = Vault::open(dir.path())?;
    reopened.unlock(PASSWORD)?;
    assert_eq!(reopened.list()?, [entry]);
    assert!(reopened.resolve_field(&original, "password").is_err());
    assert_eq!(
        reopened.resolve_field("cloudflare", "username")?.as_str(),
        USER
    );
    assert_eq!(
        reopened.resolve_field("cloudflare", "password")?.as_str(),
        SECRET
    );
    Ok(())
}

#[test]
fn names_and_values_are_validated_before_replacing_a_record() -> Result<()> {
    let dir = tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some(PASSWORD))?;
    vault.save(&example(), &values())?;
    assert!(valid_name("A.1_b-3") && valid_name(&"a".repeat(64)));
    for bad in ["", ".", "..", "a/b", "a b", "名字", &"a".repeat(65)] {
        assert!(!valid_name(bad));
        let mut entry = example();
        entry.name = bad.into();
        assert!(vault.save(&entry, &values()).is_err());
        let mut entry = example();
        entry.fields.push(bad.into());
        let mut fields = values();
        fields.insert(bad.into(), Zeroizing::new(SECRET.into()));
        assert!(vault.save(&entry, &fields).is_err());
    }
    let mut duplicate = example();
    duplicate.fields.push("username".into());
    assert!(vault.save(&duplicate, &values()).is_err());
    for bad in ["", "a\0b", &"a".repeat(65537)] {
        let mut fields = values();
        fields.insert("password".into(), Zeroizing::new(bad.into()));
        assert!(vault.save(&example(), &fields).is_err());
    }
    assert_eq!(vault.list()?, [example()]);
    Ok(())
}

#[test]
fn detects_ciphertext_changes_and_isolates_directories() -> Result<()> {
    let dir = tempdir()?;
    let second = tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some(PASSWORD))?;
    vault.save(&example(), &values())?;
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
    assert!(vault.resolve_field("test-alias", "password").is_err());
    Ok(())
}

/// What another window of the same user sees.
fn window(root: &std::path::Path) -> Result<Vault> {
    Vault::frontend(root)
}

#[test]
fn automatic_unlock_shares_one_lock_state_and_ends_when_turned_off() -> Result<()> {
    set_desktop();
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let password = "isolated automatic fixture";
    let mut vault = Vault::open(root)?;
    vault.initialize(Some(password))?;
    vault.save(&example(), &values())?;
    vault.lock();
    assert!(vault.enable_auto_unlock("wrong automatic fixture").is_err());
    assert!(!root.join("vault/auto-unlock.key").exists());
    vault.enable_auto_unlock(password)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(root.join("vault/auto-unlock.key"))?.permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let other = window(root)?;
    assert!(other.available_to_frontend() && other.can_manage());
    assert_eq!(other.list()?.len(), 1);
    // A new credential is saved while unlocked and refused while locked.
    let insert = |field| other.insert_field("issued", field, Zeroizing::new(SECRET.into()));
    insert("token")?;
    assert_eq!(vault.resolve_field("issued", "token")?.as_str(), SECRET);
    other.lock_frontend()?;
    assert!(insert("late").is_err());
    vault.unlock(password)?;
    vault.delete("issued")?;
    // A command outside a window still has to ask.
    assert!(Vault::open(root)?.list().is_err());

    // Handles that already exist lose and regain access together.
    other.lock_frontend()?;
    assert!(vault.is_locally_locked() && !vault.available_to_frontend());
    assert!(vault.list().is_err() && window(root)?.list().is_err());
    assert!(vault.unlock("wrong automatic fixture").is_err());
    assert!(other.is_locally_locked());
    vault.unlock(password)?;
    assert_eq!(other.list()?.len(), 1);

    vault.disable_auto_unlock()?;
    assert!(!root.join("vault/auto-unlock.key").exists());
    assert!(other.list().is_err() && !other.available_to_frontend());
    assert_eq!(window(root)?.state()?, State::Locked);
    Ok(())
}

#[test]
fn closing_the_last_window_resets_a_manual_lock() -> Result<()> {
    const ROOT: &str = "DCL_TEST_AUTO_ROOT";
    set_desktop();
    if let Some(root) = std::env::var_os(ROOT) {
        // A window that starts, reports what it sees, locks and closes.
        let vault = window(std::path::Path::new(&root))?;
        println!("unlocked={}", vault.available_to_frontend());
        vault.lock_frontend()?;
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let mut vault = Vault::open(dir.path())?;
    vault.initialize(Some("isolated automatic fixture"))?;
    let run = || -> Result<String> {
        let out = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "tests::closing_the_last_window_resets_a_manual_lock", "--nocapture"])
            .env(ROOT, dir.path())
            .output()?;
        assert!(out.status.success());
        Ok(String::from_utf8(out.stdout)?)
    };
    vault.enable_auto_unlock("isolated automatic fixture")?;
    // This process is still open: the child's lock outlives the child.
    assert!(run()?.contains("unlocked=true"));
    assert!(run()?.contains("unlocked=false"));
    assert!(vault.is_locally_locked());
    crate::auto::leave_for_test(vault.path_for_test());
    // Nobody was left, so the next window starts unlocked again.
    assert!(run()?.contains("unlocked=true"));
    assert!(run()?.contains("unlocked=true"));
    Ok(())
}
