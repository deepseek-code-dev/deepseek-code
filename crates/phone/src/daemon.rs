//! The local control channel is ephemeral. Commands are never put on disk
//! for a restarted process to replay. No PBX credentials travel over it.
use crate::{
    sip::{self, Dial},
    speech::Local,
    Line, Switch,
};
use anyhow::{ensure, Context, Result};
use deepseek_code_im::{agent_port::AgentPort, state::ImStateStore};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::{interval, timeout, Duration},
};
use tokio_util::sync::CancellationToken;

#[derive(Serialize, Deserialize)]
pub enum Command {
    Status,
    Call {
        from: String,
        to: String,
        about: String,
    },
    Hangup,
}

#[derive(Serialize, Deserialize)]
struct Address {
    port: u16,
    token: String,
}
fn address(dir: &Path) -> PathBuf {
    dir.join("phone-control.json")
}

pub async fn request(dir: &Path, command: Command) -> Result<String> {
    let addr: Address =
        serde_json::from_slice(&std::fs::read(address(dir)).context("start dcl im run first")?)?;
    timeout(Duration::from_secs(12), async {
        let mut s = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, addr.port)).await?;
        s.write_all(&serde_json::to_vec(&(addr.token, command))?)
            .await?;
        s.shutdown().await?;
        let mut result = String::new();
        s.take(65536).read_to_string(&mut result).await?;
        ensure!(
            !result.is_empty(),
            "phone command not acknowledged; check sessions before retrying"
        );
        Ok(result)
    })
    .await
    .context("phone command timeout; check sessions before retrying")?
}

struct Live {
    version: chrono::DateTime<chrono::Utc>,
    registered: watch::Receiver<bool>,
    calls: mpsc::Sender<Dial>,
    stop: CancellationToken,
    task: JoinHandle<Result<()>>,
}

async fn refresh(
    state: &ImStateStore,
    lines: &mut HashMap<String, Live>,
    switch: &Arc<Switch>,
    shutdown: &CancellationToken,
) -> Result<()> {
    state.sync_accounts_from_disk().await?;
    let accounts = state.list_channel_accounts("phone").await;
    lines.retain(|id, line| {
        let keep = accounts
            .iter()
            .any(|a| a.account_id == *id && a.updated_at == line.version)
            && !line.task.is_finished();
        if !keep {
            line.stop.cancel();
        }
        keep
    });
    for account in accounts {
        if lines.contains_key(&account.account_id) {
            continue;
        }
        let Ok(line) = serde_json::from_value::<Line>(account.data) else {
            continue;
        };
        if line.number != account.account_id || line.validate().is_err() {
            continue;
        }
        let stop = shutdown.child_token();
        let (tx, registered) = watch::channel(false);
        let (calls, rx) = mpsc::channel(1);
        let task = tokio::spawn(sip::serve(
            Arc::new(line),
            switch.clone(),
            rx,
            tx,
            stop.clone(),
        ));
        lines.insert(
            account.account_id,
            Live {
                version: account.updated_at,
                registered,
                calls,
                stop,
                task,
            },
        );
    }
    Ok(())
}

async fn handle(
    mut socket: TcpStream,
    secret: &str,
    lines: &HashMap<String, Live>,
    switch: &Switch,
) -> Result<()> {
    let mut data = Vec::new();
    timeout(
        Duration::from_millis(500),
        (&mut socket).take(4096).read_to_end(&mut data),
    )
    .await??;
    let (token, cmd): (String, Command) = serde_json::from_slice(&data)?;
    ensure!(token == secret, "invalid local token");
    let response = match cmd {
        Command::Status => serde_json::to_string(
            &lines
                .iter()
                .filter(|(_, l)| *l.registered.borrow())
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
        )?,
        Command::Hangup => if switch.hangup() {
            "Hangup requested"
        } else {
            "No active call"
        }
        .into(),
        Command::Call { from, to, about } => {
            crate::number(&to)?;
            ensure!(
                about.len() <= 512 && !about.chars().any(char::is_control),
                "invalid purpose"
            );
            let line = lines.get(&from).context("unknown phone line")?;
            let (session, reply) = oneshot::channel();
            line.calls
                .try_send(Dial { to, about, session })
                .map_err(|_| anyhow::anyhow!("busy"))?;
            reply.await?
        }
    };
    socket.write_all(response.as_bytes()).await?;
    Ok(())
}

pub struct Daemon {
    stop: CancellationToken,
    task: JoinHandle<()>,
}
impl Daemon {
    pub fn start(
        state: Arc<ImStateStore>,
        agent: Arc<dyn AgentPort>,
        dir: PathBuf,
        voice: PathBuf,
    ) -> Self {
        let stop = CancellationToken::new();
        let shutdown = stop.clone();
        let task = tokio::spawn(async move {
            if serve(state, agent, dir, voice, shutdown).await.is_err() {
                eprintln!("[phone] control unavailable");
            }
        });
        Self { stop, task }
    }
    pub async fn shutdown(self) {
        self.stop.cancel();
        let _ = self.task.await;
    }
}

async fn serve(
    state: Arc<ImStateStore>,
    agent: Arc<dyn AgentPort>,
    dir: PathBuf,
    voice: PathBuf,
    stop: CancellationToken,
) -> Result<()> {
    let _guard = stop.clone().drop_guard();
    let switch = Arc::new(Switch::new(agent, Arc::new(Local::new(voice))));
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let address = address(&dir);
    let addr = Address {
        port: listener.local_addr()?.port(),
        token: uuid::Uuid::new_v4().to_string(),
    };
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(&mut file, &addr)?;
    file.persist(&address)?;
    let mut lines = HashMap::new();
    let mut poll = interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            biased;
            _=stop.cancelled()=>break,
            _=poll.tick()=>{let _=refresh(&state,&mut lines,&switch,&stop).await;}
            Ok((s,_))=listener.accept()=>{
                if refresh(&state,&mut lines,&switch,&stop).await.is_err(){continue}
                tokio::select! {
                    _=stop.cancelled()=>break,
                    _=timeout(Duration::from_secs(10),handle(s,&addr.token,&lines,&switch))=>(),
                }
            }
        }
    }
    let _ = std::fs::remove_file(address);
    for line in lines.into_values() {
        let _ = line.task.await;
    }
    switch.drain().await;
    Ok(())
}
