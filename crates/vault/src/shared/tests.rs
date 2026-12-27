use super::*;
use std::process::Command;

#[test]
fn vault_agent_handoff() -> Result<()> {
    // Re-enter the same executable, just as the private dcl role does.
    if std::env::var_os("DCL_TEST_VAULT_AGENT").is_some() {
        return agent::run();
    }
    let root = tempfile::tempdir()?;
    let db = root.path().canonicalize()?.join("vault/credentials.db");
    let mut owner = Vault::open(root.path())?;
    owner.initialize(Some("isolated handoff fixture"))?;
    assert!(agent::start(&db, crate::storage::Key::default()).is_err());
    assert!(Peer::discover(&db).is_none());
    owner.start_agent()?;
    assert!(owner.is_peer() && owner.can_manage());
    assert_eq!(Vault::open(root.path())?.state()?, State::Locked);
    let mut entry = Entry {
        name: "before".into(),
        fields: vec!["token".into()],
        ..Entry::default()
    };
    let values = Fields::from([("token".into(), Zeroizing::new("fake-token".into()))]);
    owner.save(&entry, &values)?;
    entry.name = "after".into();
    owner.save_from(Some("before"), &entry, &Fields::new())?;
    let peer = Peer::discover(&db).context("agent not available")?;
    assert!(peer.can_manage());
    assert_eq!(peer.resolve("after", "token")?.as_str(), "fake-token");
    owner.delete("after")?;
    assert!(peer.list()?.is_empty());
    let moved = db.with_file_name("unavailable.db");
    fs::rename(&db, &moved)?;
    owner.lock_frontend()?;
    fs::rename(moved, db)?;
    assert!(!peer.available());
    assert!(owner.unlock("isolated handoff fixture").is_err());
    assert_eq!(Vault::open(root.path())?.state()?, State::Locked);
    Ok(())
}

#[test]
fn vault_agent_survives_terminal_exit_without_transferring_edit_access() -> Result<()> {
    const ROOT: &str = "DCL_TEST_UNLOCK_ROOT";
    if let Some(dir) = std::env::var_os(ROOT) {
        let mut owner = Vault::open(Path::new(&dir))?;
        owner.initialize(Some("isolated exit fixture"))?;
        owner.insert_field("site", "password", Zeroizing::new("fake-value".into()))?;
        owner.start_agent()?;
        return Ok(());
    }
    let root = tempfile::tempdir()?;
    let db = root.path().canonicalize()?.join("vault/credentials.db");
    let status = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "shared::tests::vault_agent_survives_terminal_exit_without_transferring_edit_access",
        ])
        .env(ROOT, root.path())
        .status()?;
    assert!(status.success());
    let mut peer = Peer::discover(&db).context("agent did not survive owner exit")?;
    assert!(!peer.can_manage());
    assert_eq!(peer.resolve("site", "password")?.as_str(), "fake-value");
    // The server must reject writes even if a client ignores its UI permissions.
    peer.owner = true;
    assert!(peer.delete("site").is_err());
    let entry = peer.list()?.remove(0);
    assert!(peer.save(None, &entry, &Fields::new()).is_err());
    peer.owner = false;
    peer.proof = Some(Zeroizing::new(vec![0; 48]));
    assert!(peer.delete("site").is_err());
    assert_eq!(peer.list()?.len(), 1);
    let mut panel = Vault::open(root.path())?;
    panel.join_shared();
    panel.authorize_management("isolated exit fixture")?;
    panel.delete("site")?;
    assert!(peer.list()?.is_empty());
    peer.lock()?;
    assert!(Peer::discover(&db).is_none());
    let values = Fields::from([("password".into(), Zeroizing::new("replacement".into()))]);
    assert!(panel.save(&entry, &values).is_err());
    assert_eq!(Vault::open(root.path())?.state()?, State::Locked);
    Ok(())
}

#[test]
fn shared_management_is_panel_local_and_does_not_displace_the_owner() -> Result<()> {
    const ROOT: &str = "DCL_TEST_MANAGEMENT_ROOT";
    const PASSWORD: &str = "isolated panel fixture";
    if let Some(dir) = std::env::var_os(ROOT) {
        let root = Path::new(&dir);
        let mut panel = Vault::open(root)?;
        panel.join_shared();
        assert!(panel.is_peer() && !panel.can_manage());
        assert!(panel.authorize_management("wrong").is_err());
        assert!(!panel.can_manage() && panel.delete("original").is_err());
        panel.authorize_management(PASSWORD)?;
        assert!(panel.can_manage());
        assert_eq!(Vault::open(root)?.state()?, State::Locked);
        let mut entry = Entry {
            name: "added".into(),
            fields: vec!["token".into()],
            ..Entry::default()
        };
        let values = Fields::from([("token".into(), Zeroizing::new("fixture".into()))]);
        panel.save(&entry, &values)?;
        entry.name = "renamed".into();
        panel.save_from(Some("added"), &entry, &Fields::new())?;
        panel.delete("original")?;
        drop(panel);
        let mut reopened = Vault::open(root)?;
        reopened.join_shared();
        assert!(!reopened.can_manage());
        assert!(reopened.delete("renamed").is_err());
        assert_eq!(
            reopened.resolve_field("renamed", "token")?.as_str(),
            "fixture"
        );
        return Ok(());
    }

    let root = tempfile::tempdir()?;
    let mut owner = Vault::open(root.path())?;
    owner.initialize(Some(PASSWORD))?;
    owner.insert_field("original", "token", Zeroizing::new("first".into()))?;
    owner.start_agent()?;
    let status = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "shared::tests::shared_management_is_panel_local_and_does_not_displace_the_owner",
        ])
        .env(ROOT, root.path())
        .status()?;
    assert!(status.success());
    assert!(owner.can_manage());
    assert_eq!(owner.resolve_field("renamed", "token")?.as_str(), "fixture");
    owner.delete("renamed")?;
    assert!(owner.list()?.is_empty());
    owner.lock_frontend()?;
    Ok(())
}

#[test]
fn vault_shared_peer_checks_scope_rechecks_fields_and_revokes_on_lock() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = root.path().canonicalize()?.join("vault/credentials.db");
    let mut owner = Vault::open(root.path())?;
    owner.initialize(Some("isolated peer fixture"))?;
    let mut entry = Entry {
        name: "site".into(),
        fields: vec!["token".into()],
        ..Entry::default()
    };
    let fields = Fields::from([("token".into(), Zeroizing::new("fake-value".into()))]);
    owner.save(&entry, &fields)?;
    owner.start_agent()?;
    let peer = Peer::discover(&db).context("discover")?;
    let mut second = Vault::open(root.path())?;
    second.unlock("isolated peer fixture")?;
    second.start_agent()?;
    assert!(second.is_peer());
    assert_eq!(second.state()?, State::Unlocked);
    assert_eq!(Vault::open(root.path())?.state()?, State::Locked);
    let wrong = Peer {
        db: db.with_file_name("other.db"),
        ..peer.clone()
    };
    assert!(!wrong.available());
    let insert = |peer: &Peer, field: &str| {
        peer.insert_field("site", field, Zeroizing::new("peer-fixture".into()))
    };
    assert!(insert(&wrong, "extra").is_err());
    assert_eq!(peer.list()?, [entry.clone()]);
    insert(&peer, "extra")?;
    entry.fields.push("extra".into());
    assert_eq!(
        owner.resolve_field("site", "extra")?.as_str(),
        "peer-fixture"
    );
    assert!(insert(&peer, "token").is_err());
    assert!(!peer.audit()?.join(" ").contains("peer-fixture"));
    assert_eq!(peer.resolve("site", "token")?.as_str(), "fake-value");
    assert!(peer.resolve("site", "missing").is_err());
    entry.enabled = false;
    owner.save(&entry, &Fields::new())?;
    assert!(insert(&peer, "blocked").is_err());
    assert!(peer.resolve("site", "token").is_err());
    assert!(peer.audit()?.iter().any(|s| s.contains("use denied")));
    peer.lock()?;
    assert_eq!(owner.state()?, State::Locked);
    assert_eq!(second.state()?, State::Locked);
    assert!(Peer::discover(&db).is_none());
    let mut second = Vault::open(root.path())?;
    second.unlock("isolated peer fixture")?;
    second.start_agent()?;
    assert!(!peer.available());
    assert!(insert(&peer, "revoked").is_err());
    Peer::discover(&db).context("rediscover")?.lock()?;
    assert_eq!(second.state()?, State::Locked);
    Ok(())
}
