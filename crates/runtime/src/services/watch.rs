//! Durable external triggers. Only the locally configured prompt reaches the input queue.
mod activity;
mod sources;

use super::input_queue::{self, QueueItem, QueueMode, QueueOrigin, QueueState};
use crate::{
    db::session_store::{Stores, WatchReceipt},
    runtime::RuntimePaths,
};
use activity::Activity;
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File},
    path::PathBuf,
};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Source {
    Email {
        domain: String,
        maildir: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    Webhook,
    Github {
        event: Option<String>,
    },
    Im,
    File {
        path: PathBuf,
    },
    Command {
        executable: PathBuf,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    Schedule {
        cron: String,
    },
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Limits {
    pub max_per_day: Option<u32>,
    pub min_interval: u32,
    pub pause_after_failures: Option<u32>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub name: String,
    pub source: Source,
    pub session: String,
    pub mode: QueueMode,
    pub prompt: String,
    pub resume_closed: bool,
    pub merge_seconds: u32,
    pub interval: u32,
    #[serde(default)]
    pub limits: Limits,
}

#[derive(Clone, Serialize, Deserialize)]
struct Batch {
    request: String,
    count: u64,
    due: i64,
    #[serde(default)]
    triggered_at: Option<i64>,
    #[serde(default)]
    queued_at: Option<i64>,
    queue_id: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize, Default)]
struct Retry {
    failures: u32,
    next: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl Retry {
    fn fail(&mut self, now: i64, reason: &str) {
        self.failures = self.failures.saturating_add(1);
        self.next = now + (1i64 << self.failures.min(9)).min(300);
        self.reason = Some(reason.into());
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Watch {
    config: Config,
    generation: Uuid,
    incarnation: String,
    paused: bool,
    cursor: Value,
    seen: VecDeque<String>,
    poll: Retry,
    delivery: Retry,
    pending: Option<Batch>,
    active: Option<Batch>,
    last_result: Option<Value>,
    #[serde(default)]
    activity: Activity,
}

impl Watch {
    fn add(&mut self, id: &str, now: i64) -> Result<bool> {
        ensure!(!self.paused, "Watch paused");
        ensure!(
            !id.trim().is_empty() && id.len() <= 1024,
            "Invalid event ID"
        );
        let key = format!("{:x}", Sha256::digest(id.as_bytes()));
        if self.seen.contains(&key) {
            return Ok(false);
        }
        self.seen.push_back(key);
        if self.seen.len() > 4096 {
            self.seen.pop_front();
        }
        let batch = self.pending.get_or_insert_with(|| Batch {
            request: format!("watch:{}", Uuid::new_v4()),
            count: 0,
            due: now + i64::from(self.config.merge_seconds),
            triggered_at: Some(now),
            queued_at: None,
            queue_id: None,
        });
        batch.count += 1;
        Ok(true)
    }
}

type Registry = BTreeMap<String, Watch>;

#[derive(Clone)]
pub struct Watches {
    dir: PathBuf,
    data_dir: PathBuf,
}

pub struct Wake {
    pub session: String,
    pub request: String,
}

impl Watches {
    pub fn new(paths: &RuntimePaths) -> Self {
        Self {
            dir: paths.layout().state_dir("watch"),
            data_dir: paths.data_dir.clone(),
        }
    }

    fn lock(&self, filename: &str) -> Result<File> {
        fs::create_dir_all(&self.dir)?;
        Ok(File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.dir.join(filename))?)
    }

    pub fn host_lock(&self) -> Result<File> {
        let lock = self.lock("host.lock")?;
        lock.try_lock()
            .context("Another watch host is already running")?;
        Ok(lock)
    }

    // Readers see either complete snapshot. Serialize writers across CLI processes, never over I/O to a source.
    fn load(&self) -> Result<Registry> {
        match fs::read(self.dir.join("registry.json")) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Registry::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn update<T>(&self, edit: impl FnOnce(&mut Registry) -> Result<T>) -> Result<T> {
        let lock = self.lock("registry.lock")?;
        lock.lock()?;
        let mut all = self.load()?;
        let previous = serde_json::to_vec(&all)?;
        let result = edit(&mut all)?;
        let bytes = serde_json::to_vec(&all)?;
        if previous == bytes {
            return Ok(result);
        }
        let tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
        std::io::Write::write_all(&mut tmp.as_file(), &bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(self.dir.join("registry.json"))?;
        Ok(result)
    }

    pub fn create(&self, stores: &Stores, config: Config) -> Result<Value> {
        ensure!(
            (1..=64).contains(&config.name.len())
                && config
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "Invalid watch name"
        );
        ensure!(
            !config.prompt.trim().is_empty() && config.prompt.len() <= 65536,
            "Provide a prompt of 1–65536 bytes"
        );
        ensure!(config.interval > 0, "Interval must be positive");
        ensure!(
            config.limits.max_per_day != Some(0) && config.limits.pause_after_failures != Some(0),
            "Limits must be positive"
        );
        let cursor = config.source.initial()?;
        let incarnation = stores
            .open_session(&config.session)?
            .incarnation()
            .to_owned();
        self.update(|all| {
            let key = |name: &str| name.replace('-', "_").to_ascii_uppercase();
            ensure!(
                !all.keys().any(|name| key(name) == key(&config.name)),
                "Watch name or secret key already in use"
            );
            let watch = Watch {
                config,
                generation: Uuid::new_v4(),
                incarnation,
                cursor,
                paused: false,
                seen: VecDeque::new(),
                poll: Retry::default(),
                delivery: Retry::default(),
                pending: None,
                active: None,
                last_result: None,
                activity: Activity::default(),
            };
            let status = watch.status(None);
            all.insert(watch.config.name.clone(), watch);
            Ok(status)
        })
    }

    pub fn pause(&self, name: &str, paused: bool) -> Result<Value> {
        self.update(|all| {
            let w = all.get_mut(name).context("Unknown watch")?;
            w.paused = paused;
            w.generation = Uuid::new_v4();
            w.activity.pause_reason = None;
            if !paused {
                w.poll = Retry::default();
                w.delivery = Retry::default();
                w.activity.turn_failures = 0;
            }
            Ok(w.status(None))
        })
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        self.update(|all| {
            all.remove(name).context("Unknown watch")?;
            Ok(())
        })
    }

    pub fn emit(&self, name: &str, id: &str) -> Result<bool> {
        self.update(|all| {
            all.get_mut(name)
                .context("Unknown watch")?
                .add(id, Utc::now().timestamp())
        })
    }

    pub fn receive(
        &self,
        name: &str,
        authenticate: impl FnOnce(&Source) -> Result<String>,
    ) -> Result<bool> {
        self.update(|all| {
            let w = all.get_mut(name).context("Unknown watch")?;
            let id = authenticate(&w.config.source)?;
            w.add(&id, Utc::now().timestamp())
        })
    }

    pub async fn poll(&self, once: bool) -> Result<()> {
        let now = Utc::now().timestamp();
        for (name, snapshot) in self.load()? {
            if snapshot.paused
                || snapshot.config.source.push_only()
                || (!once && snapshot.poll.next > now)
            {
                continue;
            }
            let result = snapshot
                .config
                .source
                .poll(&snapshot.cursor, &self.data_dir)
                .await;
            // Slow or timed-out sources still need a full interval/backoff after returning.
            let now = Utc::now().timestamp();
            self.update(|all| {
                let Some(w) = all
                    .get_mut(&name)
                    .filter(|w| w.generation == snapshot.generation)
                else {
                    return Ok(());
                };
                match result {
                    Ok((cursor, ids)) => {
                        for id in ids {
                            w.add(&id, now)?;
                        }
                        w.cursor = cursor;
                        w.poll = Retry {
                            next: now + i64::from(w.config.interval),
                            ..Retry::default()
                        };
                    }
                    Err(error) => {
                        let reason = match error.to_string().as_str() {
                            "Vault locked" => "vault_locked",
                            "Vault field unavailable" | "Vault unavailable" => "vault_unavailable",
                            "Source timed out" => "source_timeout",
                            _ => "source_unavailable",
                        };
                        w.poll.fail(now, reason);
                        w.failure(reason, w.poll.failures, now);
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    // Save the request key with the cursor BEFORE enqueue. Replaying it after a crash is idempotent.
    pub fn dispatch(&self, stores: &Stores, now: i64) -> Result<(Vec<Value>, Vec<Wake>)> {
        let mut events = Vec::new();
        let mut wakes = Vec::new();
        for (name, snapshot) in self.load()? {
            if snapshot.paused
                || snapshot.delivery.next > now
                || (snapshot.active.is_none() && !snapshot.due(now))
            {
                continue;
            }
            self.update(|all| {
                let Some(w) = all
                    .get_mut(&name)
                    .filter(|w| w.generation == snapshot.generation)
                else {
                    return Ok(());
                };
                if w.deliver(stores, now, &mut events, &mut wakes).is_err() {
                    w.delivery.fail(now, "delivery_failed");
                    w.failure("delivery_failed", w.delivery.failures, now);
                }
                Ok(())
            })?;
        }
        Ok((events, wakes))
    }

    /// A failed child may have finished a turn. Only retry if it never claimed the item.
    pub fn finish(&self, stores: &Stores, request: &str, success: bool) -> Result<Option<Value>> {
        self.update(|all| {
            let Some(w) = all
                .values_mut()
                .find(|w| w.active.as_ref().is_some_and(|b| b.request == request))
            else {
                return Ok(None);
            };
            let now = Utc::now().timestamp();
            let Ok(receipt) = w.active_receipt(stores) else {
                // The target may have disappeared while the child was running. Keep other rules alive.
                w.delivery.fail(now, "receipt_unavailable");
                w.failure("receipt_unavailable", w.delivery.failures, now);
                return Ok(None);
            };
            if receipt.terminal() {
                return Ok(Some(w.record(&receipt, now)));
            }
            if !success && !w.paused && receipt.status == "queued" {
                w.delivery.fail(now, "resume_failed");
                w.failure("resume_failed", w.delivery.failures, now);
            }
            Ok(None)
        })
    }

    /// A one-shot resume must not consume an older user prompt, an edited item or a replacement session.
    pub fn authorize(&self, incarnation: &str, item: &QueueItem) -> Result<()> {
        ensure!(
            self.load()?
                .values()
                .any(|w| w.config.resume_closed && w.matches(incarnation, item)),
            "Watch input is no longer authorized"
        );
        Ok(())
    }

    pub fn wakes_idle(&self, incarnation: &str, item: &QueueItem) -> Result<bool> {
        Ok(item.request_id.starts_with("watch:")
            && self.load()?.values().any(|w| w.matches(incarnation, item)))
    }
}

impl Watch {
    fn matches(&self, incarnation: &str, item: &QueueItem) -> bool {
        !self.paused
            && self.incarnation == incarnation
            && self.config.session == item.session_id
            && item.state == QueueState::Queued
            && item.revision == 1
            && item.prompt_origin == "scheduled"
            && self
                .active
                .as_ref()
                .is_some_and(|b| b.queue_id == Some(item.id) && b.request == item.request_id)
    }

    fn deliver(
        &mut self,
        stores: &Stores,
        now: i64,
        events: &mut Vec<Value>,
        wakes: &mut Vec<Wake>,
    ) -> Result<()> {
        let target = stores.open_recorded(&self.config.session, &self.incarnation)?;
        if let Some(batch) = &self.active {
            let id = batch.queue_id.context("Missing queue receipt")?;
            let receipt = target.watch_receipt(id, &batch.request)?;
            if receipt.terminal() {
                events.push(self.record(&receipt, now));
                if self.paused {
                    return Ok(());
                }
            } else if receipt.status != "queued" {
                self.delivery = Retry::default();
                return Ok(());
            }
        }
        let c = &self.config;
        if self.active.is_none() && self.due(now) {
            let batch = self.pending.as_mut().unwrap();
            let item = target.enqueue(
                &batch.request,
                &Value::String(c.prompt.clone()),
                c.mode,
                QueueOrigin::Scheduled,
            )?;
            batch.queue_id = Some(item.id);
            batch.queued_at = Some(now);
            self.activity.admitted(now);
            events.push(
                json!({"name":c.name,"queue_id":item.id,"status":item.state,"count":batch.count}),
            );
            self.active = self.pending.take();
            self.delivery = Retry::default();
        }
        if self.active.is_some()
            && c.resume_closed
            && !stores.session_present(&c.session)?
            && !stores.execution_active_for(&c.session)?
            && !input_queue::is_paused(stores, &c.session)?
        {
            if let Some(item) = stores.next_desktop_input(&c.session)? {
                if self.matches(target.incarnation(), &item) {
                    wakes.push(Wake {
                        session: c.session.clone(),
                        request: item.request_id,
                    });
                    return Ok(());
                }
            }
        }
        self.delivery = Retry::default();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::SessionStore;

    fn config(session: String) -> Config {
        Config {
            name: "demo".into(),
            source: Source::Webhook,
            session,
            mode: QueueMode::NextTurn,
            prompt: "fixed".into(),
            resume_closed: false,
            merge_seconds: 0,
            interval: 60,
            limits: Limits::default(),
        }
    }

    #[test]
    fn legacy_rules_and_resume_failures_keep_the_original_queue_request() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = RuntimePaths::new(dir.path().join("data"))?;
        let db = paths.open_database()?;
        let session = SessionStore::new(db.clone()).create(dir.path(), "mock", "mock")?;
        let host = Watches::new(&paths);
        let mut cfg = config(session);
        cfg.resume_closed = true;
        cfg.limits.pause_after_failures = Some(2);
        host.create(&db, cfg)?;
        host.emit("demo", "one")?;
        let now = Utc::now().timestamp();
        let request = host.dispatch(&db, now)?.1.remove(0).request;
        for paused in [false, true] {
            host.finish(&db, &request, false)?;
            let row = host.status(&db, "demo")?;
            assert_eq!(row["paused"], paused);
            assert_eq!(row["reason"], "resume_failed");
        }
        assert!(host.dispatch(&db, now + 600)?.1.is_empty());
        host.pause("demo", false)?;
        assert_eq!(host.dispatch(&db, now + 601)?.1[0].request, request);
        let mut old = serde_json::to_value(host.load()?.remove("demo").unwrap())?;
        old.as_object_mut().unwrap().remove("activity");
        old["config"].as_object_mut().unwrap().remove("limits");
        for key in ["triggered_at", "queued_at"] {
            old["active"].as_object_mut().unwrap().remove(key);
        }
        let restored: Watch = serde_json::from_value(old)?;
        assert_eq!(restored.config.limits.max_per_day, None);
        assert_eq!(restored.active.unwrap().request, request);
        Ok(())
    }

    #[test]
    fn limits_merge_across_restart_and_reset_at_utc_midnight() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = RuntimePaths::new(dir.path().join("data"))?;
        let store = SessionStore::new(paths.open_database()?);
        let id = store.create(dir.path(), "mock", "mock")?;
        let db = paths.open_stores()?;
        let host = Watches::new(&paths);
        let mut cfg = config(id.clone());
        cfg.limits.max_per_day = Some(2);
        cfg.limits.min_interval = 30;
        host.create(&db, cfg)?;
        let emit = |key, now| host.update(|all| all.get_mut("demo").unwrap().add(key, now));
        let settle = |now| -> Result<()> {
            let item = db.next_desktop_input(&id)?.unwrap();
            db.open_session(&id)?.edit_queue(
                item.id,
                item.revision,
                crate::db::session_store::QueueEdit::Cancel,
            )?;
            assert_eq!(host.status(&db, "demo")?["status"], "cancelled");
            assert_eq!(host.dispatch(&db, now)?.0[0]["status"], "cancelled");
            Ok(())
        };
        assert!(emit("a", 100)?);
        assert_eq!(host.dispatch(&db, 100)?.0.len(), 1);
        settle(101)?;
        assert!(emit("b", 102)?);
        assert!(Watches::new(&paths).dispatch(&db, 129)?.0.is_empty());
        assert_eq!(host.dispatch(&db, 130)?.0.len(), 1);
        settle(131)?;
        assert!(emit("c", 200)?);
        assert!(emit("d", 201)?);
        assert!(!emit("d", 202)?);
        host.pause("demo", true)?;
        host.pause("demo", false)?;
        assert!(host.dispatch(&db, 86_399)?.0.is_empty());
        let events = Watches::new(&paths).dispatch(&db, 86_400)?.0;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["count"], 2);
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn vault_values_are_scoped_to_the_command_and_lock_stops_launch() -> Result<()> {
        use deepseek_code_vault::{Vault, Zeroizing};
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let paths = RuntimePaths::new(dir.path().join("data"))?;
        let store = SessionStore::new(paths.open_database()?);
        let session = store.create(dir.path(), "mock", "mock")?;
        let db = paths.open_stores()?;
        let vault = Vault::open(&paths.data_dir)?;
        vault.initialize(Some("test-fixture-only"))?;
        vault.insert_field("fixture", "token", Zeroizing::new("isolated-marker".into()))?;
        let script = dir.path().join("check");
        crate::test_executable::write(&script, "#!/bin/sh\ntest \"$WATCH_FIXTURE_KEY\" = isolated-marker && test -z \"$HOME\" || exit 1\necho \"$WATCH_FIXTURE_KEY\"\n")?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let host = Watches::new(&paths);
        let mut cfg = config(session.clone());
        cfg.source = Source::Command {
            executable: script,
            env: BTreeMap::from([("WATCH_FIXTURE_KEY".into(), "vault://fixture/token".into())]),
        };
        host.create(&db, cfg)?;
        host.poll(true).await?;
        assert_eq!(host.status(&db, "demo")?["status"], "pending");
        assert_eq!(host.dispatch(&db, Utc::now().timestamp())?.0.len(), 1);
        assert_eq!(db.next_desktop_input(&session)?.unwrap().content, "fixed");
        assert!(std::env::var_os("WATCH_FIXTURE_KEY").is_none());
        vault.lock();
        host.poll(true).await?;
        let history = host.history(&db, "demo", 10)?;
        assert!(history.iter().any(|r| r["reason"] == "vault_locked"));
        for text in [
            fs::read_to_string(host.dir.join("registry.json"))?,
            history.iter().map(Value::to_string).collect(),
            host.status(&db, "demo")?.to_string(),
        ] {
            assert!(!text.contains("isolated-marker"));
        }
        Ok(())
    }

    #[test]
    fn durable_batch_retries_without_duplicates_and_never_follows_a_replaced_session() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let paths = RuntimePaths::new(dir.path().join("data"))?;
        let db = paths.open_database()?;
        let session = SessionStore::new(db.clone()).create(dir.path(), "mock", "mock")?;
        let host = Watches::new(&paths);
        let _guard = host.host_lock()?;
        assert!(host.host_lock().is_err());
        host.create(
            &db,
            Config {
                name: "demo".into(),
                source: Source::Webhook,
                session: session.clone(),
                mode: QueueMode::NextTurn,
                prompt: "check".into(),
                resume_closed: true,
                merge_seconds: 10,
                interval: 30,
                limits: Limits::default(),
            },
        )?;
        host.emit("demo", "first")?;
        let snapshot = host.load()?.remove("demo").unwrap();
        let due = snapshot.pending.as_ref().unwrap().due;
        assert!(host.dispatch(&db, due - 1)?.0.is_empty());
        host.update(|all| {
            all.get_mut("demo").unwrap().incarnation = "replacement".into();
            Ok(())
        })?;
        assert!(host.dispatch(&db, due)?.0.is_empty());
        assert!(db.next_desktop_input(&session)?.is_none());
        assert_eq!(host.list(&db)?[0]["delivery"]["failures"], 1);
        host.update(|all| {
            all.get_mut("demo").unwrap().incarnation = snapshot.incarnation.clone();
            Ok(())
        })?;
        // Simulate a crash after queue admission, before recording the receipt.
        let before = host.load()?;
        let (events, wakes) = host.dispatch(&db, due + 3)?;
        assert_eq!(events.len(), 1);
        assert_eq!(wakes.len(), 1);
        host.update(|all| {
            *all = before;
            Ok(())
        })?;
        let (replay, _) = Watches::new(&paths).dispatch(&db, due + 4)?;
        assert_eq!(events, replay);
        let mut item = db.next_desktop_input(&session)?.unwrap();
        host.authorize(&snapshot.incarnation, &item)?;
        item.revision += 1;
        assert!(host.authorize(&snapshot.incarnation, &item).is_err());
        Ok(())
    }
}
