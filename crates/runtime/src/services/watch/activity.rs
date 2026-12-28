//! Read-through receipts and bounded, content-free activity for one rule.
use super::*;

const DAY: i64 = 86_400;
const HISTORY: usize = 100;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Activity {
    last_queued_at: Option<i64>,
    daily_count: u32,
    pub(super) turn_failures: u32,
    pub(super) pause_reason: Option<String>,
    history: VecDeque<Value>,
}

impl Activity {
    fn today(&self, now: i64) -> u32 {
        if self
            .last_queued_at
            .is_some_and(|t| t.div_euclid(DAY) == now.div_euclid(DAY))
        {
            self.daily_count
        } else {
            0
        }
    }

    pub(super) fn admitted(&mut self, now: i64) {
        self.daily_count = self.today(now).saturating_add(1);
        self.last_queued_at = Some(now);
    }

    fn remember(&mut self, value: Value) {
        self.history.push_front(value);
        self.history.truncate(HISTORY);
    }
}

impl WatchReceipt {
    pub(super) fn terminal(&self) -> bool {
        matches!(self.status.as_str(), "completed" | "failed" | "cancelled")
    }
}

impl Watch {
    fn limited_until(&self, now: i64) -> Option<i64> {
        let last = self.activity.last_queued_at?;
        let limits = &self.config.limits;
        let mut next = last + i64::from(limits.min_interval);
        if limits
            .max_per_day
            .is_some_and(|max| self.activity.today(now) >= max)
        {
            next = next.max((now.div_euclid(DAY) + 1) * DAY);
        }
        (next > now).then_some(next)
    }

    pub(super) fn due(&self, now: i64) -> bool {
        self.pending.as_ref().is_some_and(|b| b.due <= now) && self.limited_until(now).is_none()
    }

    fn stop_on_limit(&mut self, reason: &str, failures: u32) {
        if !self.paused
            && self
                .config
                .limits
                .pause_after_failures
                .is_some_and(|n| failures >= n)
        {
            self.paused = true;
            self.generation = Uuid::new_v4();
            self.activity.pause_reason = Some(reason.into());
            eprintln!(
                "{}",
                json!({"name":self.config.name,"alert":"watch_paused","reason":reason,"failures":failures})
            );
        }
    }

    pub(super) fn failure(&mut self, reason: &str, failures: u32, now: i64) {
        self.stop_on_limit(reason, failures);
        let row = json!({"name":self.config.name,"session":self.config.session,"time":now,
            "queue_id":self.active.as_ref().and_then(|b| b.queue_id),
            "status":"blocked","reason":reason,"failures":failures,"paused":self.paused});
        eprintln!("{row}");
        self.activity.remember(row);
    }

    fn batch_row(&self, batch: &Batch, status: &str, receipt: Option<&WatchReceipt>) -> Value {
        json!({"name":self.config.name,"session":self.config.session,"queue_id":batch.queue_id,
            "status":status,"count":batch.count,"triggered_at":batch.triggered_at,
            "queued_at":batch.queued_at,"turn_id":receipt.and_then(|r|r.turn_id.as_ref()),
            "started_at":receipt.and_then(|r|r.started_at.as_ref()),
            "ended_at":receipt.and_then(|r|r.ended_at.as_ref()),
            "elapsed_ms":receipt.and_then(|r|r.elapsed_ms)})
    }

    pub(super) fn record(&mut self, receipt: &WatchReceipt, now: i64) -> Value {
        let batch = self.active.take().unwrap();
        let mut result = self.batch_row(&batch, &receipt.status, Some(receipt));
        result["time"] = json!(now);
        if receipt.status == "failed" {
            result["reason"] = json!("turn_failed");
            self.activity.turn_failures = self.activity.turn_failures.saturating_add(1);
            self.stop_on_limit("turn_failed", self.activity.turn_failures);
        } else {
            self.activity.turn_failures = 0;
        }
        self.last_result = Some(result.clone());
        self.activity.remember(result.clone());
        self.delivery = Retry::default();
        result
    }

    pub(super) fn active_receipt(&self, stores: &Stores) -> Result<WatchReceipt> {
        let batch = self.active.as_ref().context("Missing active batch")?;
        stores
            .open_recorded(&self.config.session, &self.incarnation)
            .and_then(|db| {
                db.watch_receipt(
                    batch.queue_id.context("Missing queue receipt")?,
                    &batch.request,
                )
            })
    }

    // Inspect a snapshot: a --once host can exit before an online session finishes.
    // Never consume its receipt here; the next host still owes stdout the final event.
    fn current(&self, stores: &Stores) -> Option<Value> {
        let batch = self.active.as_ref()?;
        let mut row = match self.active_receipt(stores) {
            Ok(receipt) => {
                let status = match receipt.status.as_str() {
                    "claimed" | "handoff" => "running",
                    status => status,
                };
                self.batch_row(batch, status, Some(&receipt))
            }
            Err(_) => self.batch_row(batch, "blocked", None),
        };
        match row["status"].as_str() {
            Some("blocked") => row["reason"] = json!("receipt_unavailable"),
            Some("failed") => row["reason"] = json!("turn_failed"),
            _ => {}
        }
        Some(row)
    }

    pub(super) fn status(&self, current: Option<Value>) -> Value {
        let c = &self.config;
        let now = Utc::now().timestamp();
        let limited = self.limited_until(now);
        let live = current.as_ref().and_then(|v| v["status"].as_str());
        let terminal = matches!(live, Some("completed" | "failed" | "cancelled"));
        let reason = if self.paused {
            Some(self.activity.pause_reason.as_deref().unwrap_or("paused"))
        } else if self.delivery.failures > 0 && !terminal {
            Some(self.delivery.reason.as_deref().unwrap_or("delivery_failed"))
        } else if live == Some("blocked") {
            Some("receipt_unavailable")
        } else if self.pending.is_some() && limited.is_some() && (self.active.is_none() || terminal)
        {
            Some("rate_limited")
        } else if self.poll.failures > 0 {
            Some(self.poll.reason.as_deref().unwrap_or("source_unavailable"))
        } else {
            None
        };
        let last = if terminal {
            current.as_ref()
        } else {
            self.last_result.as_ref()
        };
        let status = if reason.is_some() {
            "blocked"
        } else if self.active.is_some() && !terminal {
            live.unwrap_or("queued")
        } else if self.pending.is_some() {
            "pending"
        } else {
            last.and_then(|v| v["status"].as_str()).unwrap_or("idle")
        };
        json!({"name":c.name,"source":json!(c.source)["kind"],"session":c.session,
            "mode":c.mode,"paused":self.paused,"resume_closed":c.resume_closed,
            "initialized":!self.cursor.is_null(),"poll":self.poll,"delivery":self.delivery,
            "pending":self.pending.as_ref().map_or(0, |b| b.count),
            "queue_id":self.active.as_ref().filter(|_|!terminal).and_then(|b| b.queue_id),
            "last_result":last,"status":status,"reason":reason,"current":current.as_ref().filter(|_|!terminal),
            "limits":c.limits,"admitted_today":self.activity.today(now),"limited_until":limited,
            "turn_failures":self.activity.turn_failures})
    }
}

impl Watches {
    fn named(&self, name: &str) -> Result<Watch> {
        self.load()?.remove(name).context("Unknown watch")
    }

    pub fn list(&self, stores: &Stores) -> Result<Vec<Value>> {
        Ok(self
            .load()?
            .values()
            .map(|w| w.status(w.current(stores)))
            .collect())
    }

    pub fn status(&self, stores: &Stores, name: &str) -> Result<Value> {
        let w = self.named(name)?;
        Ok(w.status(w.current(stores)))
    }

    pub fn history(&self, stores: &Stores, name: &str, limit: usize) -> Result<Vec<Value>> {
        let w = self.named(name)?;
        let mut rows = w.activity.history.clone();
        if let Some(row) = w.current(stores) {
            rows.push_front(row);
        }
        if let Some(batch) = &w.pending {
            rows.push_front(w.batch_row(batch, "pending", None));
        }
        rows.truncate(limit.min(HISTORY));
        Ok(rows.into())
    }
}

#[test]
fn history_retains_only_the_latest_entries() {
    let mut activity = Activity::default();
    for i in 0..105 {
        activity.remember(json!(i));
    }
    assert_eq!(activity.history.len(), 100);
    assert_eq!(activity.history[0], 104);
}
