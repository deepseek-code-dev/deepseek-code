use super::*;
use crate::db::session_store::state;

fn remove_settings(session: &SessionDb) -> Result<()> {
    session.write(|w| {
        w.0.execute(
            "DELETE FROM deepseek_code_peripheral_settings WHERE key GLOB 'app-server.*'",
            [],
        )?;
        Ok(())
    })
}

#[test]
fn restore_only_app_state_from_real_chunked_export() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stores = Stores::open(root.path())?;
    let session = stores.create("restore", Default::default())?;
    let message = session.write(|w| w.append("user", &"x".repeat(CHUNK + 1)))?;
    let identity = json!({"turn":"t","id":"t-user","clientId":"client"});
    let git = json!({"branch":"test"});
    let item = json!({"id":"submission","clientUserMessageId":"next",
        "input":[{"type":"text","text":"a".repeat(CHUNK + 1)}]});
    let queue = json!({"items":[item],"paused":false,"claim":{"id":"submission","token":"old"}});
    session.write(|w| {
        w.0.execute(
            "INSERT INTO deepseek_code_delivery_receipts VALUES('steer','digest','call','tool')",
            [],
        )?;
        Ok(())
    })?;
    let steer = json!({"turn":"t","id":"steer-item","clientId":null});
    assert!(session.import_app_server(
        &git,
        7,
        &queue,
        &json!({(message.clone()):identity, "steer":steer})
    )?);
    session.write(|w| state::set_local(w.0, "app-server.pending.ignored", "not an input"))?;
    let mut out = Vec::new();
    Stores::export_session(root.path(), "restore", &mut out)?;
    remove_settings(&session)?;
    session.restore_app_server(out.as_slice())?;
    let reopened = stores.open_session("restore")?;
    assert_eq!(reopened.app_git_info()?, git);
    assert_eq!(
        reopened.app_queue()?,
        (7, json!({"items":[item],"paused":true}))
    );
    assert_eq!(reopened.read(|r| r.app_input(&message))?, Some(identity));
    assert_eq!(reopened.read(|r| r.app_input("steer"))?, Some(steer));
    assert_eq!(
        reopened.read(|r| state::local(r.0, "app-server.pending.ignored"))?,
        None
    );
    reopened.save_app_queue(7, &json!({"items":[],"paused":false}))?;
    assert!(reopened.restore_app_server(out.as_slice()).is_err());
    assert_eq!(
        reopened.app_queue()?,
        (8, json!({"items":[],"paused":false}))
    );
    Ok(())
}

#[test]
fn rejects_damaged_stale_deleted_and_reused_exports() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stores = Stores::open(root.path())?;
    let session = stores.create("restore", Default::default())?;
    session.save_app_git_info(&json!({"branch":"original"}))?;
    let mut out = Vec::new();
    Stores::export_session(root.path(), "restore", &mut out)?;
    remove_settings(&session)?;
    let mut damaged = out.clone();
    let offset = damaged.windows(8).position(|s| s == b"original").unwrap();
    damaged[offset] = b'X';
    assert!(session.restore_app_server(damaged.as_slice()).is_err());
    assert!(session.restore_app_server(&out[..out.len() - 1]).is_err());
    assert!(session
        .restore_app_server([out.as_slice(), b"{}\n"].concat().as_slice())
        .is_err());
    session.write(|w| w.append("user", "newer"))?;
    assert!(session.restore_app_server(out.as_slice()).is_err());
    assert!(session.app_git_info()?.is_null());
    session.delete()?;
    assert!(session.restore_app_server(out.as_slice()).is_err());
    assert!(stores.open_session("restore").is_err());
    let reused = stores.create("restore", Default::default())?;
    assert!(reused.restore_app_server(out.as_slice()).is_err());
    assert!(reused.app_git_info()?.is_null());
    Ok(())
}

#[test]
fn rejects_partial_input_match_without_writing_any_setting() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stores = Stores::open(root.path())?;
    let session = stores.create("restore", Default::default())?;
    let message = session.write(|w| w.append("user", "hello"))?;
    session.write(|w| {
        let identity = json!({"turn":"t","id":"t-user","clientId":null}).to_string();
        state::set_local(w.0, &format!("{INPUT}{message}"), &identity)?;
        state::set_local(w.0, "app-server.input.unrelated", &identity)
    })?;
    let mut out = Vec::new();
    Stores::export_session(root.path(), "restore", &mut out)?;
    remove_settings(&session)?;
    assert!(session.restore_app_server(out.as_slice()).is_err());
    assert_eq!(session.read(|r| r.app_input(&message))?, None);
    assert_eq!(session.app_queue()?, (0, Value::Null));
    Ok(())
}
