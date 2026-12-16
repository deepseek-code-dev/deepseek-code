use super::*;
use crate::Fields;

#[test]
fn vault_shared_peer_checks_scope_rechecks_fields_and_revokes_on_lock() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = root.path().canonicalize()?.join("vault/credentials.db");
    let owner = Vault::open(root.path())?;
    owner.initialize(Some("isolated peer fixture"))?;
    let mut entry = Entry {
        name: "site".into(),
        fields: vec!["token".into()],
        ..Entry::default()
    };
    let fields = Fields::from([("token".into(), Zeroizing::new("fake-value".into()))]);
    owner.save(&entry, &fields)?;
    let nonce = || {
        use aes_gcm::aead::{rand_core::RngCore, OsRng};
        let mut id = [0; 16];
        OsRng.fill_bytes(&mut id);
        id
    };
    serve(&db, owner.clone(), nonce())?;
    let peer = Peer::discover(&db).context("discover")?;
    assert!(serve(&db, owner.clone(), nonce()).is_err());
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
    assert!(Peer::discover(&db).is_none());
    owner.unlock("isolated peer fixture")?;
    serve(&db, owner.clone(), nonce())?;
    assert!(!peer.available());
    assert!(insert(&peer, "revoked").is_err());
    Peer::discover(&db).context("rediscover")?.lock()?;
    assert_eq!(owner.state()?, State::Locked);
    Ok(())
}
