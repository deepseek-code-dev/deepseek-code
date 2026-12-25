//! Commands of a remote project. The task record, logs and notices are local;
//! the host runs the command in the foreground and relays its output.
use super::*;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

const CHUNK: usize = 256 * 1024;

/// On the host: takes new output of a running command. It also means that the
/// call is waited for elsewhere, so it never moves to the background here.
pub(crate) struct Relay {
    /// Bytes sent per stream. A client that connects again sets them back.
    pub sent: Arc<[AtomicU64; 2]>,
    /// `(stream, offset, bytes)`; false when nothing can be sent now.
    pub send: Arc<dyn Fn(usize, u64, &[u8]) -> bool + Send + Sync>,
}

tokio::task_local! { static RELAY: Arc<Relay>; }

pub(crate) async fn relayed<F: Future>(relay: Relay, future: F) -> F::Output {
    RELAY.scope(Arc::new(relay), future).await
}

pub(super) fn relay() -> Option<Arc<Relay>> {
    RELAY.try_with(Clone::clone).ok()
}

impl Relay {
    /// Sends what the logs gained. The files keep whatever cannot be sent yet.
    pub(super) fn pump(&self, directory: &Path) {
        use std::io::{Read, Seek, SeekFrom};
        for (stream, name) in ["stdout.log", "stderr.log"].into_iter().enumerate() {
            let Ok(mut file) = std::fs::File::open(directory.join(name)) else {
                continue;
            };
            loop {
                let at = self.sent[stream].load(Ordering::Acquire);
                let mut chunk = Vec::new();
                let read = file
                    .seek(SeekFrom::Start(at))
                    .and_then(|_| (&mut file).take(CHUNK as u64).read_to_end(&mut chunk));
                if read.is_err() || chunk.is_empty() || !(self.send)(stream, at, &chunk) {
                    break;
                }
                // Lost to a client that has just connected again and set the
                // offset back; that offset is the right one.
                let _ = self.sent[stream].compare_exchange(
                    at,
                    at + chunk.len() as u64,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
    }
}

/// On the local computer: the parts of a `Bash` call that the local task
/// handles instead of the host.
pub(crate) struct RemoteShell {
    background: bool,
    timeout: Duration,
    explicit: bool,
    command: String,
    description: String,
}

impl RemoteShell {
    /// Removes the scheduling arguments from `input`.
    pub(crate) fn take(input: &mut Value) -> Result<Self> {
        let command = input["command"].as_str().context("command required")?.to_owned();
        let description = input["description"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or(&command)
            .to_owned();
        let background = input["run_in_background"] == true;
        let requested = input["timeout"].as_f64();
        anyhow::ensure!(
            requested.is_none_or(|ms| ms.is_finite() && (1.0..=86_400_000.0).contains(&ms)),
            "Bash timeout must be between 1 and 86400000 milliseconds"
        );
        let mut ms = requested
            .map_or_else(|| super::super::default_bash_timeout_secs() * 1000, |ms| ms as u64);
        if !background {
            ms = ms.min(600_000);
        }
        if let Some(fields) = input.as_object_mut() {
            fields.remove("run_in_background");
            fields.remove("timeout");
        }
        Ok(Self {
            background,
            timeout: Duration::from_millis(ms),
            explicit: requested.is_some(),
            command,
            description,
        })
    }

    pub(crate) async fn run<Start, Running>(self, start: Start) -> Result<Value>
    where
        Start: FnOnce([std::fs::File; 2]) -> Running + Send + 'static,
        Running: Future<Output = Result<Value>> + Send + 'static,
    {
        if BATCH_ENTRY.try_with(|_| ()).is_ok() {
            // Keep the same cancellation semantics as an unmanaged local
            // entry. Dropping the RPC stops the command on the host.
            let logs = [tempfile::tempfile()?, tempfile::tempfile()?];
            return tokio::time::timeout(self.timeout, start(logs))
                .await
                .context("Remote Bash batch entry timed out")?;
        }
        let (root, session, id) = managed_session_context()
            .context("Commands on a remote host need an engine session")?;
        let limit = (self.background && self.explicit).then_some(self.timeout);
        let spawn = move |(stdout, stderr): (PathBuf, PathBuf)| {
            tokio::spawn(async move {
                // Read again for the result, which does not repeat the output.
                let create = |path| {
                    let mut options = std::fs::OpenOptions::new();
                    options.read(true).write(true).create(true).truncate(true).open(path)
                };
                let logs = [create(stdout)?, create(stderr)?];
                let running = start(logs);
                let result = match limit {
                    // Dropping the call stops the command on the host.
                    Some(limit) => tokio::time::timeout(limit, running).await.unwrap_or_else(|_| {
                        Ok(json!({"success":false,"timed_out":true,"is_error":true,"exit_code":null,"error":format!("Stopped after {} ms", limit.as_millis())}))
                    }),
                    None => running.await,
                };
                // A failed command reports its result as error text.
                result.or_else(|error| match serde_json::from_str::<Value>(&error.to_string()) {
                    Ok(mut value) if value.is_object() => {
                        value["success"] = json!(false);
                        Ok(value)
                    }
                    _ => Err(error),
                })
            })
        };
        let finished = run_foreground_managed(
            root,
            session,
            id,
            (!self.background).then_some(self.timeout),
            &self.description,
            &self.command,
            spawn,
            |value| value,
        )
        .await?;
        Ok(match finished {
            Ok(value) | Err(value) => value,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[tokio::test]
    async fn bash_commands_remote_timeout_drops_rpc_without_backgrounding() {
        let shell = RemoteShell::take(&mut json!({"command":"pwd","timeout":5})).unwrap();
        let run = shell.run(|_| std::future::pending());
        let err = BATCH_ENTRY.scope((), run).await.unwrap_err();
        assert!(err.to_string().contains("timed out"));
    }

    #[test]
    fn output_is_sent_once_and_again_after_a_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("stdout.log"), "hello ").unwrap();
        let got: Arc<Mutex<Vec<(u64, String)>>> = Default::default();
        let open = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let relay = Relay {
            sent: Arc::new([AtomicU64::new(0), AtomicU64::new(0)]),
            send: {
                let (got, open) = (got.clone(), open.clone());
                Arc::new(move |stream, at, data| {
                    assert_eq!(stream, 0);
                    if !open.load(Ordering::Acquire) {
                        return false;
                    }
                    got.lock().unwrap().push((at, String::from_utf8_lossy(data).into()));
                    true
                })
            },
        };
        relay.pump(dir.path());
        relay.pump(dir.path());
        open.store(false, Ordering::Release);
        std::fs::write(dir.path().join("stdout.log"), "hello world").unwrap();
        relay.pump(dir.path());
        // The client has only the first two bytes when it returns.
        relay.sent[0].store(2, Ordering::Release);
        open.store(true, Ordering::Release);
        relay.pump(dir.path());
        assert_eq!(*got.lock().unwrap(), [(0, "hello ".into()), (2, "llo world".into())]);
    }

    #[test]
    fn scheduling_arguments_stay_local() {
        let mut input = json!({"command":"make","run_in_background":true,"timeout":5000,"cwd":"/x"});
        let shell = RemoteShell::take(&mut input).unwrap();
        assert!(shell.background && shell.explicit);
        assert_eq!(input, json!({"command":"make","cwd":"/x"}));
        assert!(RemoteShell::take(&mut json!({"command":"x","timeout":0})).is_err());
    }
}
