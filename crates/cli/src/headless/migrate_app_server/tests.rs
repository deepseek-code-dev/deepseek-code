use super::*;
use rusqlite::params;
use serde_json::json;
use uuid::Uuid;

fn legacy(root: &Path) -> Result<(RuntimePaths, Connection)> {
    let paths = RuntimePaths::new(root.to_owned())?;
    fs::create_dir_all(root.join("data"))?;
    let db = Connection::open(root.join("data").join(LEGACY))?;
    db.execute_batch(
        "CREATE TABLE threads(id TEXT PRIMARY KEY, cwd TEXT, git_info TEXT,
             revision INTEGER NOT NULL DEFAULT 0, queue TEXT NOT NULL DEFAULT 'null');
         CREATE TABLE thread_inputs(thread TEXT NOT NULL, message TEXT NOT NULL,
             identity TEXT NOT NULL, PRIMARY KEY(thread, message));",
    )?;
    Ok((paths, db))
}

fn queue() -> Value {
    json!({"paused":true, "items":[
        {"id":"b", "clientUserMessageId":"phone", "input":[{"type":"text","text":"second"}]},
        {"id":"a", "clientUserMessageId":"web", "input":[{"type":"text","text":"first"}]}
    ]})
}

fn thread(db: &Connection, id: &str, cwd: &Path) -> Result<()> {
    db.execute(
        "INSERT INTO threads VALUES(?1, ?2, ?3, 7, ?4)",
        params![
            id,
            cwd.to_string_lossy(),
            json!({"branch":"main"}).to_string(),
            queue().to_string()
        ],
    )?;
    Ok(())
}

fn mapping(db: &Connection, id: &str, message: &str) -> Result<Value> {
    let identity = json!({"turn":"turn", "id":"item", "clientId":"phone"});
    db.execute(
        "INSERT INTO thread_inputs VALUES(?1, ?2, ?3)",
        params![id, message, identity.to_string()],
    )?;
    Ok(identity)
}

#[test]
fn restores_matching_messages_including_inputs_without_metadata() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (paths, db) = legacy(dir.path())?;
    let stores = paths.open_stores()?;
    let mut expected = Vec::new();
    for with_thread in [true, false] {
        let id = Uuid::new_v4().to_string();
        let session = stores.create(&id, Default::default())?;
        let message = session.write(|w| w.append("user", "hello"))?;
        let identity = mapping(&db, &id, &message)?;
        if with_thread {
            thread(&db, &id, dir.path())?;
        }
        expected.push((session, message, identity));
    }
    migrate(&paths)?;
    for (session, message, identity) in &expected {
        assert_eq!(
            session.read(|r| r.app_input(message))?.as_ref(),
            Some(identity)
        );
    }
    let session = &expected[0].0;
    assert_eq!(session.app_queue()?, (7, queue()));
    assert_eq!(session.app_git_info()?, json!({"branch":"main"}));
    Ok(())
}

#[test]
fn never_revives_deleted_threads_or_queues_for_reused_ids() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (paths, db) = legacy(dir.path())?;
    let stores = paths.open_stores()?;
    let [deleted, missing, ambiguous, reused] = std::array::from_fn(|_| Uuid::new_v4().to_string());
    for id in [&deleted, &missing, &ambiguous, &reused] {
        thread(&db, id, dir.path())?;
    }
    stores.create(&deleted, Default::default())?.delete()?;
    mapping(&db, &missing, "no-shard")?;
    let old = stores.create(&reused, Default::default())?;
    mapping(&db, &reused, &old.write(|w| w.append("user", "same"))?)?;
    old.delete()?;
    let replacement = stores.create(&reused, Default::default())?;
    replacement.write(|w| w.append("user", "same"))?;
    let existing = stores.create(&ambiguous, Default::default())?;
    migrate(&paths)?;
    assert!(stores.global().conversation(&deleted)?.is_none());
    assert!(stores.global().conversation(&missing)?.is_none());
    for session in [existing, replacement] {
        assert_eq!(session.app_queue()?, (0, Value::Null));
        assert_eq!(session.app_git_info()?, Value::Null);
    }
    Ok(())
}

#[test]
fn resumes_only_the_checkpointed_incarnation_and_never_overwrites_edits() -> Result<()> {
    for replace in [false, true] {
        let dir = tempfile::tempdir()?;
        let (paths, db) = legacy(dir.path())?;
        let stores = paths.open_stores()?;
        let id = Uuid::new_v4().to_string();
        thread(&db, &id, dir.path())?;
        let session = stores.create(&id, Default::default())?;
        let checkpoint = Progress::Created {
            id: id.clone(),
            incarnation: session.incarnation().to_owned(),
        };
        checkpoint.save(&dir.path().join("data"))?;
        if replace {
            session.delete()?;
            let new = stores.create(&id, Default::default())?;
            migrate(&paths)?;
            assert_eq!(new.app_queue()?, (0, Value::Null));
        } else {
            migrate(&paths)?;
            assert_eq!(session.app_queue()?, (7, queue()));
            let edited = json!({"paused":false,"items":[]});
            session.save_app_queue(7, &edited)?;
            // Model interruption after shard commit but before final marker.
            checkpoint.save(&dir.path().join("data"))?;
            migrate(&paths)?;
            assert_eq!(session.app_queue()?, (8, edited));
        }
    }
    Ok(())
}

#[test]
fn concurrent_processes_cut_over_once_and_leave_backup_offline() -> Result<()> {
    const CHILD: &str = "DCL_TEST_APP_SERVER_MIGRATION_ROOT";
    if let Some(root) = std::env::var_os(CHILD) {
        return migrate(&RuntimePaths::new(root.into())?);
    }
    let dir = tempfile::tempdir()?;
    let (paths, db) = legacy(dir.path())?;
    let id = Uuid::new_v4().to_string();
    thread(&db, &id, dir.path())?;
    drop(db);
    let backup = dir.path().join("data").join(LEGACY);
    let before = fs::read(&backup)?;
    let spawn = || -> Result<_> {
        Ok(std::process::Command::new(std::env::current_exe()?)
            .arg("--exact")
            .arg(std::thread::current().name().unwrap())
            .env(CHILD, dir.path())
            .spawn()?)
    };
    let mut first = spawn()?;
    let mut second = spawn()?;
    let results = [first.wait()?, second.wait()?];
    assert!(results.iter().all(|status| status.success()));
    assert_eq!(fs::read(&backup)?, before);
    let stores = paths.open_stores()?;
    let session = stores.open_session(&id)?;
    assert_eq!(session.app_queue()?, (7, queue()));
    session.delete()?;
    fs::write(backup, b"not a database")?;
    migrate(&paths)?;
    assert!(stores.global().conversation(&id)?.is_none());
    Ok(())
}
