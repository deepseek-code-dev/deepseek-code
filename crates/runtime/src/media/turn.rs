//! A replay supplies the source stamps for subsequent authorized segment Reads.
//! Never use a process-wide path index: two sessions may have attached different
//! versions of the same path. Repeated projections only warn once per turn.
use super::*;
use crate::db::session_store::{GlobalPreferences, GlobalSetting, Stores};
use crate::native_engine::tool_loop::EngineEvent;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    future::Future,
    sync::{LazyLock, Mutex},
    time::SystemTime,
};
use tokio::sync::mpsc;

const MAX_WARNED_SESSIONS: usize = 256;
static SESSION_WARNED: LazyLock<Mutex<HashMap<String, HashSet<String>>>> =
    LazyLock::new(Default::default);

fn record_session_warning(name: &str) -> bool {
    let Some(session) = crate::native_engine::request_identity::current_session_id() else {
        return true;
    };
    let mut sessions = SESSION_WARNED.lock().unwrap_or_else(|e| e.into_inner());
    if !sessions.contains_key(&session) && sessions.len() >= MAX_WARNED_SESSIONS {
        sessions.clear();
    }
    sessions.entry(session).or_default().insert(name.to_owned())
}

struct Turn {
    events: mpsc::Sender<EngineEvent>,
    stores: Option<std::sync::Arc<Stores>>,
    warned: RefCell<HashSet<String>>,
    sources: RefCell<HashMap<PathBuf, (u64, SystemTime)>>,
}

tokio::task_local! { static TURN: Turn; }

pub(crate) async fn scope<F: Future>(
    events: mpsc::Sender<EngineEvent>,
    stores: Option<std::sync::Arc<Stores>>,
    future: F,
) -> F::Output {
    TURN.scope(
        Turn {
            events,
            stores,
            warned: RefCell::default(),
            sources: RefCell::default(),
        },
        future,
    )
    .await
}

pub(super) fn voice() -> Result<
    Option<(
        crate::services::voice::VoiceConfig,
        crate::runtime::RuntimePaths,
    )>,
> {
    let Ok(Some(stores)) = TURN.try_with(|turn| turn.stores.clone()) else {
        return Ok(None);
    };
    // The recording and its weights belong to the same account, even when the
    // process default differs from this session's --data-dir.
    let paths = crate::runtime::RuntimePaths::new(stores.data_dir().to_owned())?;
    Ok(stores
        .global_preference(GlobalSetting::MachinePreference("voice"))?
        .map(|config| (config, paths)))
}

pub(super) fn progress(message: String) {
    let _ = TURN.try_with(|turn| turn.events.try_send(EngineEvent::MediaNotice(message)));
}

pub(super) fn remember(snapshot: &Snapshot) {
    if let Some(modified) = snapshot.modified {
        let _ = TURN.try_with(|turn| {
            turn.sources
                .borrow_mut()
                .insert(PathBuf::from(&snapshot.name), (snapshot.size, modified));
        });
    }
}

pub(crate) fn validate_segment(path: &Path, args: &Value) -> Result<()> {
    if ![
        "start_seconds",
        "end_seconds",
        "fps",
        "resolution",
        "output",
        "scan",
    ]
    .iter()
    .any(|k| !args[*k].is_null())
    {
        return Ok(());
    }
    let key = crate::runtime::canonical_path(path).unwrap_or_else(|| path.to_owned());
    if let Ok(Some((original, (size, modified)))) = TURN.try_with(|turn| {
        let sources = turn.sources.borrow();
        sources
            .get(path)
            .map(|stamp| (path, *stamp))
            .or_else(|| sources.get(&key).map(|stamp| (key.as_path(), *stamp)))
    }) {
        ensure!(
            original == key
                && fs::metadata(original).is_ok_and(|m| m.is_file()
                    && m.len() == size
                    && m.modified().ok() == Some(modified)),
            "{}: original media is gone or changed; reattach it to read another segment",
            path.display()
        );
    }
    Ok(())
}

pub(crate) async fn warn(name: &str, reason: &str) {
    let file = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    let line = format!("{file}: {reason}").replace(char::is_control, " ");
    if let Ok(Some(tx)) = TURN.try_with(|turn| {
        let first_in_turn = turn.warned.borrow_mut().insert(name.to_owned());
        (first_in_turn && record_session_warning(name)).then(|| turn.events.clone())
    }) {
        let _ = tx.send(EngineEvent::MediaNotice(line)).await;
    }
}
