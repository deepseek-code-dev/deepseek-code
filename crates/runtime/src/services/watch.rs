//! Durable external triggers. Only the locally configured prompt reaches the input queue.
mod sources;

use super::input_queue::{self, QueueItem, QueueMode, QueueOrigin, QueueState};
use crate::{db::session_store::Stores, runtime::RuntimePaths};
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
    },
    Schedule {
        cron: String,
    },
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
}

#[derive(Clone, Serialize, Deserialize)]
struct Batch {
    request: String,
    count: u64,
    due: i64,
    queue_id: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize, Default)]
struct Retry {
    failures: u32,
    next: i64,
}

impl Retry {
    fn fail(&mut self, now: i64) {
        self.failures = self.failures.saturating_add(1);
        self.next = now + (1i64 << self.failures.min(9)).min(300);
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
            queue_id: None,
        });
        batch.count += 1;
        Ok(true)
    }

    fn status(&self) -> Value {
        let c = &self.config;
        json!({"name":c.name,"source":json!(c.source)["kind"],"session":c.session,
            "mode":c.mode,"paused":self.paused,"resume_closed":c.resume_closed,
            "initialized":!self.cursor.is_null(),"poll":self.poll,"delivery":self.delivery,
            "pending":self.pending.as_ref().map_or(0, |b| b.count),
            "queue_id":self.active.as_ref().and_then(|b| b.queue_id),"last_result":self.last_result})
    }
}

type Registry = BTreeMap<String, Watch>;

#[derive(Clone)]
pub struct Watches(PathBuf);

pub struct Wake {
    pub session: String,
    pub request: String,
}

impl Watches {
    pub fn new(paths: &RuntimePaths) -> Self {
        Self(paths.layout().state_dir("watch"))
    }

    fn lock(&self, filename: &str) -> Result<File> {
        fs::create_dir_all(&self.0)?;
        Ok(File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.0.join(filename))?)
    }

    pub fn host_lock(&self) -> Result<File> {
        let lock = self.lock("host.lock")?;
        lock.try_lock()
            .context("Another watch host is already running")?;
        Ok(lock)
    }

    // Readers see either complete snapshot. Serialize writers across CLI processes, never over I/O to a source.
    fn load(&self) -> Result<Registry> {
        match fs::read(self.0.join("registry.json")) {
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
        let tmp = tempfile::NamedTempFile::new_in(&self.0)?;
        std::io::Write::write_all(&mut tmp.as_file(), &bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(self.0.join("registry.json"))?;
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
            };
            let status = watch.status();
            all.insert(watch.config.name.clone(), watch);
            Ok(status)
        })
    }

    pub fn list(&self) -> Result<Vec<Value>> {
        Ok(self.load()?.values().map(Watch::status).collect())
    }

    pub fn pause(&self, name: &str, paused: bool) -> Result<Value> {
        self.update(|all| {
            let w = all.get_mut(name).context("Unknown watch")?;
            w.paused = paused;
            w.generation = Uuid::new_v4();
            if !paused {
                w.poll.next = 0;
                w.delivery.next = 0;
            }
            Ok(w.status())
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
            let result = snapshot.config.source.poll(&snapshot.cursor).await;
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
                            failures: 0,
                            next: now + i64::from(w.config.interval),
                        };
                    }
                    Err(error) => {
                        w.poll.fail(now);
                        eprintln!("watch {name}: source unavailable ({error}); retry scheduled");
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
                || (snapshot.active.is_none()
                    && !snapshot.pending.as_ref().is_some_and(|b| b.due <= now))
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
                if let Err(error) = w.deliver(stores, now, &mut events, &mut wakes) {
                    w.delivery.fail(now);
                    eprintln!("watch {name}: delivery failed ({error}); retry scheduled");
                }
                Ok(())
            })?;
        }
        Ok((events, wakes))
    }

    /// Pick up a terminal receipt after a one-shot host waited for a child, without launching more work.
    pub fn finish(&self, stores: &Stores, request: &str) -> Result<Option<Value>> {
        self.update(|all| {
            let Some(w) = all
                .values_mut()
                .find(|w| w.active.as_ref().is_some_and(|b| b.request == request))
            else {
                return Ok(None);
            };
            let target = stores.open_recorded(&w.config.session, &w.incarnation)?;
            let batch = w.active.as_ref().unwrap();
            let (_, outcome) =
                target.watch_receipt(batch.queue_id.context("Missing queue receipt")?, request)?;
            Ok(outcome.map(|status| w.record(status, Utc::now().timestamp())))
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
    fn record(&mut self, status: String, now: i64) -> Value {
        let batch = self.active.take().unwrap();
        let result = json!({"name":self.config.name,"queue_id":batch.queue_id,"status":status,"count":batch.count,"time":now});
        self.last_result = Some(result.clone());
        self.delivery = Retry::default();
        result
    }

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
            let (state, outcome) = target.watch_receipt(id, &batch.request)?;
            if let Some(status) = outcome {
                events.push(self.record(status, now));
            } else if state != "queued" {
                self.delivery = Retry::default();
                return Ok(());
            }
        }
        let c = &self.config;
        if self.active.is_none() && self.pending.as_ref().is_some_and(|b| b.due <= now) {
            let batch = self.pending.as_mut().unwrap();
            let item = target.enqueue(
                &batch.request,
                &Value::String(c.prompt.clone()),
                c.mode,
                QueueOrigin::Scheduled,
            )?;
            batch.queue_id = Some(item.id);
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
                    // Back off if the process exits before claiming the input. Never replay a claimed turn.
                    self.delivery.fail(now);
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
        assert_eq!(host.list()?[0]["delivery"]["failures"], 1);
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
