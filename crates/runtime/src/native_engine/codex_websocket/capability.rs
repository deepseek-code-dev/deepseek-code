//! Process-local hints, not a connection pool. A cold endpoint has one probe;
//! after its first Responses event independent sessions can stream in parallel.
use reqwest::Url;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::{sync::OwnedMutexGuard, time::Instant};

pub(super) const TTL: Duration = Duration::from_secs(30);
const LIMIT: usize = 256;

// Don't retain URLs containing credential parameters, or unbounded model names.
pub(super) type Endpoint = [u8; 32];

pub(super) fn endpoint(url: &Url, model: &str) -> Endpoint {
    Sha256::new()
        .chain_update(url.as_str())
        .chain_update([0])
        .chain_update(model)
        .finalize()
        .into()
}

#[derive(Default)]
struct Hint {
    gate: Arc<tokio::sync::Mutex<()>>,
    result: Option<(bool, Instant)>,
}

static HINTS: LazyLock<Mutex<HashMap<Endpoint, Hint>>> = LazyLock::new(Default::default);

pub(super) struct Probe {
    endpoint: Endpoint,
    guard: Option<OwnedMutexGuard<()>>,
}

impl Probe {
    pub(super) async fn begin(endpoint: Endpoint) -> Option<Self> {
        let gate = {
            let mut hints = HINTS.lock().unwrap();
            if hints.len() >= LIMIT && !hints.contains_key(&endpoint) {
                // Never evict a probe or a waiter. At capacity with all probes
                // busy, use HTTP rather than allowing unbounded growth.
                let oldest = hints
                    .iter()
                    .filter(|(_, hint)| Arc::strong_count(&hint.gate) == 1)
                    .min_by_key(|(_, hint)| hint.result.map(|(_, until)| until))
                    .map(|(key, _)| *key)?;
                hints.remove(&oldest);
            }
            hints.entry(endpoint).or_default().gate.clone()
        };
        // Cancellation simply releases the gate without publishing a refusal.
        let guard = gate.lock_owned().await;
        let result = HINTS.lock().unwrap()[&endpoint].result;
        match result.filter(|(_, until)| *until > Instant::now()) {
            Some((false, _)) => None,
            Some((true, _)) => Some(Self {
                endpoint,
                guard: None,
            }),
            None => Some(Self {
                endpoint,
                guard: Some(guard),
            }),
        }
    }

    pub(super) fn finish(&mut self, supported: bool) {
        if let Some(hint) = HINTS.lock().unwrap().get_mut(&self.endpoint) {
            hint.result = Some((supported, Instant::now() + TTL));
        }
        self.guard = None;
    }
}
