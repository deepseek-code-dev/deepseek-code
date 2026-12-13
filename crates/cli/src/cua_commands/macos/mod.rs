//! Aqua Helper management. Status and normal dispatch never enter this module.
mod agent;
mod ensure;
mod signing;
mod transaction;

pub(super) use ensure::Report;

use anyhow::{anyhow, bail, ensure, Context, Result};
use deepseek_code_core::computer_use::ipc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::future::Future;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tokio::time::{sleep, timeout, Duration};

const LABEL: &str = "ai.deepseek.code.computer-use";
const EXEC: &str = "dcl-cua-helper";
const APP: &str = "DeepSeek Computer Use.app";
const WAIT: Duration = Duration::from_secs(5);

pub(super) struct Output {
    pub code: i32,
    pub text: String,
}

pub(super) trait System {
    async fn run(&self, tool: &str, args: &[&str]) -> Result<Output>;
    fn alive(&self, pid: u32) -> Result<bool>;

    async fn probe_with_peer(&self, socket: &Path) -> (ipc::HelperProbe, Option<u32>) {
        ipc::probe_helper_with_peer_pid(socket).await
    }
}

async fn command(sys: &impl System, tool: &str, args: &[&str]) -> Result<Output> {
    timeout(Duration::from_secs(30), sys.run(tool, args))
        .await
        .with_context(|| format!("{tool} {} timed out", args[0]))?
        .with_context(|| format!("cannot run {tool} {}", args[0]))
}

async fn checked(sys: &impl System, tool: &str, args: &[&str]) -> Result<String> {
    let out = command(sys, tool, args).await?;
    ensure!(
        out.code == 0,
        "{tool} {} failed (exit {})",
        args[0],
        out.code
    );
    Ok(out.text)
}

fn text(path: &Path) -> Result<&str> {
    let s = path.to_str().context("Helper requires UTF-8 paths")?;
    ensure!(!s.chars().any(char::is_control), "Invalid Helper path");
    Ok(s)
}

pub(super) struct Paths {
    pub app: PathBuf,
    pub plist: PathBuf,
    pub socket: PathBuf,
    pub journal: PathBuf,
    domain: String,
}

impl Paths {
    pub(super) fn new(home: &Path, socket: PathBuf, uid: u32) -> Self {
        let agents = home.join("Library/LaunchAgents");
        Self {
            app: home.join("Applications").join(APP),
            plist: agents.join(format!("{LABEL}.plist")),
            socket,
            journal: agents.join(format!(".{LABEL}.transaction")),
            domain: format!("gui/{uid}"),
        }
    }

    fn executable(&self) -> PathBuf {
        self.app.join("Contents/MacOS").join(EXEC)
    }

    fn agent_plist(&self) -> Result<Value> {
        let log = self.socket.with_file_name("cua-helper.log");
        Ok(json!({
            "Label": LABEL, "LimitLoadToSessionType": "Aqua",
            "ProgramArguments": [text(&self.executable())?, "cua", "helper", "serve", "--socket", text(&self.socket)?],
            "RunAtLoad": true, "KeepAlive": true,
            "StandardOutPath": text(&log)?, "StandardErrorPath": text(&log)?,
        }))
    }

    fn validate_agent(&self, path: &Path) -> Result<()> {
        let document: Value = plist::from_file(path).context("invalid LaunchAgent plist")?;
        ensure!(
            document == self.agent_plist()?,
            "LaunchAgent does not match this App and socket; check the data directory"
        );
        Ok(())
    }

    // Keep the lock file: unlinking it allows a second process to lock a new inode.
    async fn management_lock(&self) -> Result<File> {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.journal.with_extension("lock"))?;
        timeout(Duration::from_secs(15), async {
            loop {
                match file.try_lock() {
                    Ok(()) => return Ok(()),
                    Err(std::fs::TryLockError::WouldBlock) => {
                        sleep(Duration::from_millis(50)).await
                    }
                    Err(err) => return Err(err),
                }
            }
        })
        .await
        .context("another Helper management operation is still running")??;
        Ok(file)
    }

    async fn lock(&self, sys: &impl System) -> Result<File> {
        fs::create_dir_all(self.plist.parent().unwrap())?;
        let file = self.management_lock().await?;
        if transaction::id(&self.journal)?.is_some() {
            self.recover(sys).await?;
            bail!("Recovered an interrupted Helper installation; check status before retrying");
        }
        Ok(file)
    }

    pub(super) async fn stop(&self, sys: &impl System) -> Result<()> {
        let _guard = self.lock(sys).await?;
        let target = self.inspect(sys).await?;
        self.unload(sys, &target).await
    }

    pub(super) async fn install(
        &self,
        sys: &impl System,
        source: &Path,
        identity: Option<&str>,
        cancel: impl Future<Output = ()>,
    ) -> Result<u32> {
        tokio::pin!(cancel);
        let prepare = async {
            let guard = self.lock(sys).await?;
            let old = self.inspect(sys).await?;
            fs::create_dir_all(self.app.parent().unwrap())?;
            fs::create_dir_all(self.socket.parent().unwrap())?;
            let app = transaction::stage(&self.app)?;
            let agent = transaction::stage(&self.plist)?;
            self.prepare(
                sys,
                source,
                identity,
                &app.path().join(APP),
                &agent.path().join("agent.plist"),
            )
            .await?;
            ensure!(
                self.inspect(sys).await? == old,
                "Helper changed during preflight"
            );
            Ok::<_, anyhow::Error>((guard, old, app, agent))
        };
        let (_guard, old, app, agent) = tokio::select! {
            biased;
            _ = &mut cancel => bail!("Helper installation cancelled before activation"),
            result = prepare => result?,
        };
        let tx = self.begin(old, app, agent)?;
        let activation = async {
            self.unload(sys, &old).await?;
            tx.activate(self)?;
            let state = self.bootstrap(sys, true).await?;
            state.pid.context("new Helper is not running")
        };
        let result = tokio::select! {
            biased;
            _ = &mut cancel => Err(anyhow!("Helper activation cancelled")),
            result = activation => result,
        };
        match result {
            Ok(pid) => {
                tx.finish(self)?;
                Ok(pid)
            }
            Err(err) => {
                self.recover(sys)
                    .await
                    .with_context(|| format!("activation failed: {err:#}"))?;
                Err(err.context("Helper activation failed; previous installation state restored"))
            }
        }
    }
}
