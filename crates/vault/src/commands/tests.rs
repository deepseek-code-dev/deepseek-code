use super::*;
use crate::{Entry, Fields, Zeroizing};

fn setup() -> Result<(tempfile::TempDir, Vault)> {
    let dir = tempfile::tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some("fixture password"))?;
    vault.save(
        &Entry {
            name: "demo".into(),
            fields: vec!["username".into(), "token".into()],
            ..Default::default()
        },
        &Fields::from([
            ("username".into(), Zeroizing::new("alice".into())),
            ("token".into(), Zeroizing::new("fixture-\"value$()".into())),
        ]),
    )?;
    Ok((dir, vault))
}

#[test]
fn metadata_never_returns_values() -> Result<()> {
    let (_dir, vault) = setup()?;
    let query = |q: &str| {
        command(
            &vault,
            &q.split_whitespace().map(String::from).collect::<Vec<_>>(),
        )
    };
    assert_eq!(query("get demo token")?, ("vault://demo/token\n".into(), 0));
    assert_eq!(query("exists demo wrong")?.1, 1);
    assert_eq!(query("exists demo username")?.1, 0);
    for q in ["status", "list demo", "get demo username", "audit demo"] {
        let out = query(&format!("{q} --json"))?.0;
        serde_json::from_str::<serde_json::Value>(&out)?;
        assert!(!out.contains("alice") && !out.contains("fixture-"));
    }
    assert!(query("audit demo")?.0.contains("demo add saved"));
    assert!(query("get demo token --reveal").is_err());
    Ok(())
}

#[test]
fn references_are_checked_at_each_launch_and_masked_across_reads() -> Result<()> {
    let (_dir, vault) = setup()?;
    let refs = References::new(vault.clone());
    for bad in [
        "vault://demo",
        "vault://demo/wrong",
        "vault:///token",
        "vault://demo/token/other",
    ] {
        assert!(refs.expand(bad).is_err());
    }
    let mut args = vec![
        "-u".into(),
        "vault://demo/username:vault://demo/token".into(),
    ];
    refs.prepare(Path::new("curl"), &mut args, &mut [])?;
    assert_eq!(args[1], "alice:fixture-\"value$()");
    assert_eq!(refs.redact(&args[1]), "[REDACTED]:[REDACTED]");
    assert!(refs
        .prepare(
            Path::new("/bin/sh"),
            &mut vec!["-c".into(), "echo vault://demo/token".into()],
            &mut []
        )
        .is_err());
    let mut text = String::new();
    refs.filter(
        b"prefix fixture-"
            .as_slice()
            .chain(b"\"value$()!".as_slice()),
    )
    .read_to_string(&mut text)?;
    assert_eq!(text, "prefix [REDACTED]!");
    let mut dsb = vec![
        "-e".into(),
        "return true".into(),
        "--arg".into(),
        "token=vault://demo/token".into(),
    ];
    refs.prepare(Path::new("dsb.exe"), &mut dsb, &mut [])?;
    assert_eq!(&dsb[..2], ["--sensitive", "--no-record"]);
    assert!(refs
        .prepare(
            Path::new("dsb"),
            &mut vec!["-e".into(), "return 'vault://demo/token'".into()],
            &mut []
        )
        .is_err());
    vault.lock();
    assert!(refs.expand("vault://demo/token").is_err());
    Ok(())
}

#[test]
fn env_file_is_data_and_invalid_names_fail_closed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("demo.env");
    std::fs::write(
        &path,
        "# Test\nAPI_KEY='vault://demo/token'\nABC=$(not-run)=ok\n",
    )?;
    assert_eq!(
        env_file(&path)?,
        [
            ("API_KEY".into(), "vault://demo/token".into()),
            ("ABC".into(), "$(not-run)=ok".into())
        ]
    );
    std::fs::write(&path, "1A=value")?;
    assert!(env_file(&path).is_err());
    Ok(())
}
