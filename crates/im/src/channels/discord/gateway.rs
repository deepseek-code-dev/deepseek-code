use super::{guide, incoming::Threads, DiscordChannel, GATEWAY};
use crate::channel::{AuthState, ChatTarget, ImChannel, InboundEvent, OutboundMessage};
use crate::state::AccountRecord;
use futures::{future::BoxFuture, stream::FuturesUnordered, FutureExt, SinkExt, StreamExt};
use reqwest::Method;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{interval_at, timeout, Instant};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber;

// GUILDS (threads), GUILD_MESSAGES, DIRECT_MESSAGES, MESSAGE_CONTENT.
const INTENTS: u32 =
    1 | (1 << 9) | (1 << 12) | (1 << 15) | ((cfg!(feature = "discord-voice") as u32) << 7); // GUILD_VOICE_STATES

#[derive(Default)]
struct Session {
    id: Option<String>,
    url: Option<String>,
    seq: Option<u64>,
    threads: Threads,
    ready: bool,
}

enum End {
    Reconnect,
    Identify,
    Fatal(u16),
}

fn resume_url(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw).ok()?;
    let host = url.host_str()?;
    if url.scheme() == "wss"
        && host.starts_with("gateway")
        && host.ends_with(".discord.gg")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
    {
        Some(format!("wss://{host}"))
    } else {
        None
    }
}

impl DiscordChannel {
    async fn change(&self, tx: &mpsc::Sender<InboundEvent>, bot: &str, state: AuthState) {
        self.states.write().await.insert(bot.into(), state.clone());
        let _ = tx.try_send(InboundEvent::AuthStateChanged {
            channel_id: "discord".into(),
            state,
        });
    }

    pub(super) async fn monitor(
        &self,
        account: AccountRecord,
        tx: mpsc::Sender<InboundEvent>,
        stop: CancellationToken,
    ) {
        let mut session = Session::default();
        let bot = &account.account_id;
        #[cfg(feature = "discord-voice")]
        let mut voice = self.voice.attach(bot);
        let mut delay = 1;
        loop {
            if stop.is_cancelled() {
                break;
            }
            self.change(&tx, bot, AuthState::Connecting).await;
            let end = tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                // Even wire-level trace logging must not dump Identify/Resume or button tokens.
                end = self.connect(&account, &tx, &mut session, #[cfg(feature = "discord-voice")] &mut voice)
                    .with_subscriber(tracing::Dispatch::none()) => end.unwrap_or(End::Reconnect),
            };
            #[cfg(feature = "discord-voice")]
            voice.offline();
            if session.ready {
                delay = 1;
            }
            session.ready = false;
            match end {
                End::Fatal(code) => {
                    let state = if code == 4004 {
                        AuthState::TokenExpired {
                            account_id: bot.clone(),
                            message: "Discord rejected the Bot Token".into(),
                        }
                    } else {
                        AuthState::Error { message: format!("Discord Gateway {code}; check Message Content Intent and bot configuration") }
                    };
                    self.change(&tx, bot, state).await;
                    // Leave the failed account idle until its credentials change.
                    break;
                }
                End::Identify => session = Session::default(),
                End::Reconnect => {}
            }
            self.change(
                &tx,
                bot,
                AuthState::Disconnected {
                    reason: Some("Discord Gateway reconnecting".into()),
                },
            )
            .await;
            // Avoid Identify bursts after a failed or invalidated session.
            let seconds = if session.id.is_none() {
                delay.max(5)
            } else {
                delay
            };
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(seconds)) => {}
            }
            delay = (delay * 2).min(60);
        }
    }

    // Keep raw socket/JSON errors out of diagnostics: frames carry credentials.
    async fn connect(
        &self,
        account: &AccountRecord,
        tx: &mpsc::Sender<InboundEvent>,
        session: &mut Session,
        #[cfg(feature = "discord-voice")] voice: &mut super::voice::Gateway,
    ) -> Result<End, ()> {
        let bot = &account.account_id;
        let token = &account.data["bot_token"];
        let host = session.url.as_deref().unwrap_or(&self.gateway);
        let url = format!("{host}/?v=10&encoding=json");
        let (mut ws, _) = timeout(Duration::from_secs(20), connect_async(url))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        let Some(Ok(Message::Text(hello))) = timeout(Duration::from_secs(15), ws.next())
            .await
            .map_err(|_| ())?
        else {
            return Err(());
        };
        let hello: Value = serde_json::from_str(&hello).map_err(|_| ())?;
        if hello["op"] != 10 {
            return Err(());
        }
        let ms = hello["d"]["heartbeat_interval"]
            .as_u64()
            .filter(|n| (1..=120_000).contains(n))
            .ok_or(())?;
        let mut tick = interval_at(
            Instant::now() + Duration::from_millis(rand::random::<u64>() % ms),
            Duration::from_millis(ms),
        );
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut awaiting_ack = false;
        let auth = match (&session.id, session.seq) {
            (Some(id), Some(seq)) => json!({"op":6,"d":{"token":token,"session_id":id,"seq":seq}}),
            _ => json!({"op":2,"d":{"token":token,"intents":INTENTS,"properties":{
                "os":std::env::consts::OS,"browser":"dcl","device":"dcl"
            }}}),
        };
        timeout(
            Duration::from_secs(15),
            ws.send(Message::Text(auth.to_string())),
        )
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
        let ready_deadline = Instant::now() + Duration::from_secs(30);
        let mut callbacks: FuturesUnordered<BoxFuture<()>> = FuturesUnordered::new();
        loop {
            let frame = tokio::select! {
                _ = tokio::time::sleep_until(ready_deadline), if !session.ready => return Err(()),
                _ = callbacks.next(), if !callbacks.is_empty() => continue,
                command = async {
                    #[cfg(feature = "discord-voice")]
                    { voice.command().await }
                    #[cfg(not(feature = "discord-voice"))]
                    { std::future::pending::<(Value, Option<CancellationToken>)>().await }
                }, if session.ready => {
                    let (payload, sent) = command;
                    timeout(Duration::from_secs(5),ws.send(Message::Text(payload.to_string())))
                        .await.map_err(|_| ())?.map_err(|_| ())?;
                    if let Some(sent) = sent { sent.cancel(); }
                    continue;
                }
                _ = tick.tick() => {
                    if awaiting_ack { return Err(()); }
                    awaiting_ack = true;
                    ws.send(heartbeat(session.seq)).await.map_err(|_| ())?;
                    continue;
                }
                frame = ws.next() => frame,
            };
            let text = match frame {
                Some(Ok(Message::Text(text))) => text,
                Some(Ok(Message::Ping(_))) => {
                    ws.flush().await.map_err(|_| ())?;
                    continue;
                }
                Some(Ok(Message::Close(close))) => {
                    return Ok(match close.map(|f| u16::from(f.code)) {
                        Some(code @ (4004 | 4010..=4014)) => End::Fatal(code),
                        Some(4007 | 4009) => End::Identify,
                        _ => End::Reconnect,
                    });
                }
                Some(Ok(_)) => continue,
                _ => return Err(()),
            };
            let event: Value = serde_json::from_str(&text).map_err(|_| ())?;
            let data = &event["d"];
            match event["op"].as_u64() {
                Some(1) => ws.send(heartbeat(session.seq)).await.map_err(|_| ())?,
                Some(7) => return Ok(End::Reconnect),
                Some(9) => {
                    return Ok(if data == true {
                        End::Reconnect
                    } else {
                        End::Identify
                    })
                }
                Some(11) => awaiting_ack = false,
                Some(0) => {
                    let kind = event["t"].as_str().ok_or(())?;
                    let seq = event["s"].as_u64().ok_or(())?;
                    #[cfg(feature = "discord-voice")]
                    if kind != "READY" {
                        voice.dispatch(kind, data);
                    }
                    match kind {
                        "READY" | "RESUMED" => {
                            if kind == "READY" {
                                if data["user"]["id"] != *bot {
                                    return Ok(End::Fatal(4004));
                                }
                                let id = data["session_id"]
                                    .as_str()
                                    .filter(|s| !s.is_empty())
                                    .ok_or(())?;
                                session.id = Some(id.into());
                                session.threads = Threads::default();
                                #[cfg(feature = "discord-voice")]
                                voice.dispatch(kind, data);
                                if self.gateway == GATEWAY {
                                    session.url =
                                        data["resume_gateway_url"].as_str().and_then(resume_url);
                                }
                            }
                            session.ready = true;
                            self.change(
                                tx,
                                bot,
                                AuthState::Connected {
                                    account_id: bot.clone(),
                                    display_name: account.display_name.clone(),
                                },
                            )
                            .await;
                        }
                        "MESSAGE_CREATE" => {
                            if session.id.is_none() {
                                return Err(());
                            }
                            if let Some(message) = session.threads.message(bot, data) {
                                // A full queue drops the connection, not the sequence to replay.
                                tx.try_send(message).map_err(|_| ())?;
                            }
                        }
                        "INTERACTION_CREATE" => {
                            if let (Some(action), Some(key)) =
                                (session.threads.button(bot, data), data["token"].as_str())
                            {
                                if !key.is_empty()
                                    && key
                                        .bytes()
                                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                                    && callbacks.len() < 32
                                {
                                    let path = format!(
                                        "/interactions/{}/{key}/callback",
                                        action.action_id
                                    );
                                    // The ACK is not an approval. Only the Hub can resolve it.
                                    callbacks.push(async move {
                                        let ack =
                                            self.api.request(Method::POST, &path, None, |r| {
                                                r.json(&json!({"type":6}))
                                            });
                                        if matches!(
                                            timeout(Duration::from_secs(3), ack).await,
                                            Ok(Ok(_))
                                        ) {
                                            let _ = tx.send(InboundEvent::CardAction(action)).await;
                                        }
                                    }.boxed());
                                }
                            }
                        }
                        _ => {
                            session.threads.update(kind, data);
                            if let Some(channel) = (kind == "GUILD_CREATE")
                                .then(|| guide::newly_added(data, chrono::Utc::now()))
                                .flatten()
                            {
                                let target = ChatTarget {
                                    channel_id: "discord".into(),
                                    account_id: bot.clone(),
                                    chat_id: channel,
                                    thread_id: None,
                                };
                                let text = guide::welcome(bot, cfg!(feature = "discord-voice"));
                                callbacks.push(
                                    async move {
                                        let _ = self.send(&target, OutboundMessage::text(text)).await;
                                    }
                                    .boxed(),
                                );
                            }
                        }
                    }
                    session.seq = Some(seq);
                }
                _ => {}
            }
        }
    }
}

fn heartbeat(seq: Option<u64>) -> Message {
    Message::Text(json!({"op":1,"d":seq}).to_string())
}
