//! Keeps the configured lines registered and serves the local control channel.
use crate::{
    sip::{self, Dial, Started},
    speech::Local,
    Line, Switch,
};
use anyhow::{ensure, Context, Result};
pub use deepseek_code_im::phone::{request, Command};
use deepseek_code_im::{
    agent_port::AgentPort,
    phone::{Address, Order, Placed},
    state::ImStateStore,
};
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::{interval, timeout, Duration},
};
use tokio_util::sync::CancellationToken;

struct Live {
    outbound: bool,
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
        let outbound = line.outbound;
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
                outbound,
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

async fn place(order: Order, lines: &HashMap<String, Live>) -> Result<Started> {
    order.validate()?;
    let line = match &order.from {
        Some(from) => lines.get(from).context("unknown phone line")?,
        None => {
            let mut outbound = lines.values().filter(|l| l.outbound);
            let line = outbound.next().context(
                "no phone line may call out; add one with dcl phone add --allow-outbound",
            )?;
            ensure!(
                outbound.next().is_none(),
                "several phone lines may call out; name one in `from`"
            );
            line
        }
    };
    ensure!(line.outbound, "this phone line may not call out");
    ensure!(
        *line.registered.borrow(),
        "the phone line is not registered with its server"
    );
    let (started, reply) = oneshot::channel();
    line.calls
        .try_send(Dial {
            to: order.to,
            about: order.opening,
            brief: order.brief,
            language: order.language,
            started,
        })
        .map_err(|_| anyhow::anyhow!("the phone line is busy"))?;
    reply.await.context("the call could not be started")
}

async fn handle(
    socket: TcpStream,
    secret: &str,
    lines: &HashMap<String, Live>,
    switch: &Switch,
) -> Result<()> {
    let mut socket = BufReader::new(socket);
    let mut data = Vec::new();
    timeout(
        Duration::from_millis(500),
        (&mut socket).take(65536).read_until(b'\n', &mut data),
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
            let (started, reply) = oneshot::channel();
            line.calls
                .try_send(Dial {
                    to,
                    about,
                    brief: String::new(),
                    language: None,
                    started,
                })
                .map_err(|_| anyhow::anyhow!("busy"))?;
            reply.await?.session
        }
        Command::Place(order) => {
            let call = place(order, lines).await;
            let reply = match &call {
                Ok(call) => Placed::Started {
                    session: call.session.clone(),
                    directory: call.directory.clone(),
                },
                Err(e) => Placed::Refused(e.to_string()),
            };
            let mut reply = serde_json::to_vec(&reply)?;
            reply.push(b'\n');
            let sent = socket.write_all(&reply).await;
            if let Ok(call) = call {
                tokio::spawn(async move {
                    // Whoever asked for the call is its only owner.
                    if sent.is_ok() {
                        tokio::select! {
                            _ = call.ended.cancelled() => return,
                            _ = socket.read_u8() => (),
                        }
                    }
                    call.hangup.cancel();
                });
            }
            return Ok(());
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
    let address = Address::path(&dir);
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
