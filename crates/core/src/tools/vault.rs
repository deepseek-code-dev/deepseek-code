//! An authorized foreground tool owns the capability. A Brush thread can
//! outlive it after promotion; keep its output filter but revoke new lookups.
use deepseek_code_vault::{References, Vault};
use std::future::Future;
use std::sync::{Arc, Weak};

#[cfg(unix)]
pub(super) mod bridge;

tokio::task_local! {
    static ACTIVE: Weak<References>;
}

pub(crate) async fn scope<F: Future>(vault: Option<Vault>, future: F) -> F::Output {
    let owner = vault.map(|v| Arc::new(References::new(v)));
    let active = owner.as_ref().map(Arc::downgrade).unwrap_or_default();
    ACTIVE.scope(active, future).await
}

pub(super) fn carry<F: Future>(future: F) -> impl Future<Output = F::Output> {
    ACTIVE.scope(ACTIVE.try_with(Clone::clone).unwrap_or_default(), future)
}

pub(super) fn current() -> Option<References> {
    ACTIVE
        .try_with(Weak::upgrade)
        .ok()
        .flatten()
        .as_deref()
        .cloned()
}
