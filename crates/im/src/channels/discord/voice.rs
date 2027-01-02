//! Voice signalling on the existing, authenticated bot Gateway. A guild has at
//! most one voice state for this bot. Never move it to satisfy another request.
mod media;

use super::snowflake;
use crate::calls::{
    CallAccess, CallCapabilities, CallControl, CallRef, CallSpeaker, Connection, JoinVia, Participant, Speakers,
};
use crate::channel::ChatTarget;
use crate::{ImError, ImResult};
use async_trait::async_trait;
use serde_json::{json, Value};
use songbird::ConnectionInfo;
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Voice(Mutex<HashMap<String, Weak<Account>>>);

pub(super) struct Gateway {
    account: Arc<Account>,
    commands: mpsc::UnboundedReceiver<Command>,
}

struct Account {
    bot: String,
    state: Mutex<State>,
    commands: mpsc::UnboundedSender<Command>,
}

#[derive(Default)]
struct State {
    online: bool,
    sources: HashMap<String, String>,
    guilds: HashMap<String, Guild>,
}

#[derive(Default)]
struct Guild {
    members: HashMap<String, (String, Participant)>,
    active: Option<Slot>,
}

struct Slot {
    id: Uuid,
    room: String,
    requester: String,
    sent: bool,
    speak: bool,
    updates: watch::Sender<Snapshot>,
}

// The token here is a short-lived voice credential, never the bot token.
#[derive(Clone, Default)]
struct Snapshot {
    online: bool,
    session: Option<String>,
    server: Option<(String, String)>,
    members: HashMap<String, Participant>,
    removed: bool,
    empty: bool,
    /// Muted by the server, or without the Speak permission.
    silenced: bool,
}

enum Command {
    Join(String, Uuid),
    Leave(String, CancellationToken),
}

fn id(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| snowflake(s))
}

impl Voice {
    pub(super) fn attach(&self, bot: &str) -> Gateway {
        let (tx, commands) = mpsc::unbounded_channel();
        let account = Arc::new(Account {
            bot: bot.into(),
            state: Mutex::default(),
            commands: tx,
        });
        let mut bots = self.0.lock().unwrap();
        bots.retain(|_, a| a.strong_count() > 0);
        bots.insert(bot.into(), Arc::downgrade(&account));
        Gateway { account, commands }
    }

    /// Lets a call start in a thread before the Gateway has mentioned it.
    pub(super) fn add_thread(&self, thread: &ChatTarget) {
        let (Some(account), Some(leaf)) = (self.account(thread), &thread.thread_id) else {
            return;
        };
        let mut state = account.state.lock().unwrap();
        if let Some(guild) = state.sources.get(&thread.chat_id).cloned() {
            state.sources.insert(leaf.clone(), guild);
        }
    }

    fn account(&self, target: &ChatTarget) -> Option<Arc<Account>> {
        self.0.lock().unwrap().get(&target.account_id)?.upgrade()
    }
}

impl State {
    fn online(&mut self, online: bool) {
        self.online = online;
        for slot in self.guilds.values().filter_map(|g| g.active.as_ref()) {
            slot.updates.send_modify(|s| s.online = online);
        }
    }

    fn current(&self, source: &ChatTarget, sender: &str) -> Option<(&str, &str)> {
        if !self.online || source.channel_id != "discord" {
            return None;
        }
        let leaf = source.thread_id.as_ref().unwrap_or(&source.chat_id);
        let guild = self.sources.get(leaf)?;
        let (room, person) = self.guilds.get(guild)?.members.get(sender)?;
        (!person.bot).then_some((guild, room))
    }
}

impl Guild {
    fn update(&mut self, bot: &str, data: &Value) {
        let Some(user) = id(&data["user_id"]) else {
            return;
        };
        let channel = id(&data["channel_id"]);
        let old = self.members.remove(user);
        if let Some(room) = channel {
            let member = &data["member"];
            let identity = &member["user"];
            let person = Participant {
                id: user.into(),
                sender_id: Some(user.into()),
                name: member["nick"]
                    .as_str()
                    .or(identity["global_name"].as_str())
                    .or(identity["username"].as_str())
                    .map(str::to_owned)
                    .or_else(|| old.as_ref().and_then(|(_, p)| p.name.clone())),
                bot: user == bot
                    || identity["bot"]
                        .as_bool()
                        .unwrap_or_else(|| old.as_ref().is_some_and(|(_, p)| p.bot)),
            };
            self.members.insert(user.into(), (room.into(), person));
        }
        let Some(slot) = self.active.as_ref().filter(|s| s.sent) else {
            return;
        };
        if user != bot
            && channel != Some(&slot.room)
            && !old.is_some_and(|(room, _)| room == slot.room)
        {
            return;
        }
        slot.updates.send_modify(|s| {
            if user == bot {
                if channel != Some(&slot.room)
                    || (!slot.speak && data["self_mute"] != true)
                    || data["self_deaf"] == true
                {
                    s.removed = true;
                    return;
                }
                s.silenced = data["mute"] == true || data["suppress"] == true;
                if let Some(session) = data["session_id"].as_str().filter(|x| !x.is_empty()) {
                    s.session = Some(session.into());
                }
            } else if channel == Some(&slot.room) {
                s.members.insert(user.into(), self.members[user].1.clone());
            } else {
                s.members.remove(user);
                if !s.members.values().any(|p| !p.bot) {
                    s.empty = true;
                }
            }
        });
    }
}

impl Gateway {
    pub(super) fn offline(&self) {
        self.account.state.lock().unwrap().online(false);
    }

    pub(super) fn dispatch(&self, kind: &str, data: &Value) {
        let bot = self.account.bot.as_str();
        let mut state = self.account.state.lock().unwrap();
        match kind {
            "READY" => {
                // A fresh Identify invalidates all old leases. A RESUME, in
                // contrast, preserves the existing voice state and never rejoins.
                for (guild, g) in &state.guilds {
                    if g.active.as_ref().is_some_and(|s| s.sent) {
                        let _ = self
                            .account
                            .commands
                            .send(Command::Leave(guild.clone(), CancellationToken::new()));
                    }
                }
                *state = State {
                    online: true,
                    ..Default::default()
                }
            }
            "RESUMED" => state.online(true),
            "GUILD_CREATE" | "GUILD_DELETE" => {
                let Some(guild) = id(&data["id"]) else { return };
                state.guilds.remove(guild);
                state.sources.retain(|_, g| g != guild);
                if kind == "GUILD_CREATE" {
                    let entry = state.guilds.entry(guild.into()).or_default();
                    for v in data["voice_states"].as_array().into_iter().flatten() {
                        entry.update(bot, v);
                    }
                    // Initial voice states can omit the embedded member.
                    for m in data["members"].as_array().into_iter().flatten() {
                        let user = &m["user"];
                        if let Some((_, p)) =
                            id(&user["id"]).and_then(|uid| entry.members.get_mut(uid))
                        {
                            p.bot |= user["bot"] == true;
                            p.name = p.name.take().or_else(|| {
                                m["nick"]
                                    .as_str()
                                    .or(user["username"].as_str())
                                    .map(str::to_owned)
                            });
                        }
                    }
                }
            }
            "MESSAGE_CREATE" => {
                if let (Some(leaf), Some(guild)) = (id(&data["channel_id"]), id(&data["guild_id"]))
                {
                    state.sources.insert(leaf.into(), guild.into());
                }
            }
            "THREAD_DELETE" | "CHANNEL_DELETE" => {
                if let Some(channel) = id(&data["id"]) {
                    state.sources.remove(channel);
                }
            }
            "VOICE_STATE_UPDATE" => {
                if let Some(guild) = id(&data["guild_id"]) {
                    state
                        .guilds
                        .entry(guild.into())
                        .or_default()
                        .update(bot, data);
                }
            }
            "VOICE_SERVER_UPDATE" => {
                let Some(slot) = id(&data["guild_id"])
                    .and_then(|g| state.guilds.get(g))
                    .and_then(|g| g.active.as_ref())
                    .filter(|s| s.sent)
                else {
                    return;
                };
                // Null endpoint means the voice server is being replaced.
                let endpoint = data["endpoint"].as_str();
                eprintln!("[IM Discord] voice server {}", endpoint.unwrap_or("not assigned yet"));
                let server = endpoint
                    .filter(|v| valid_endpoint(v))
                    .zip(data["token"].as_str().filter(|t| !t.is_empty()))
                    .map(|(host, token)| (host.into(), token.into()));
                slot.updates.send_modify(|s| s.server = server);
            }
            _ => (),
        }
    }

    pub(super) async fn command(&mut self) -> (Value, Option<CancellationToken>) {
        loop {
            let (guild, room, mute, sent) =
                match self.commands.recv().await.expect("account holds sender") {
                    Command::Join(guild, id) => {
                        let mut state = self.account.state.lock().unwrap();
                        let Some(g) = state.guilds.get_mut(&guild) else {
                            continue;
                        };
                        let Some(slot) = g.active.as_mut().filter(|s| s.id == id) else {
                            continue;
                        };
                        if !g
                            .members
                            .get(&slot.requester)
                            .is_some_and(|(r, p)| r == &slot.room && !p.bot)
                        {
                            slot.updates.send_modify(|s| s.removed = true);
                            continue;
                        }
                        slot.sent = true;
                        slot.updates.send_modify(|s| {
                            s.members = g
                                .members
                                .values()
                                .filter(|(r, _)| r == &slot.room)
                                .map(|(_, p)| (p.id.clone(), p.clone()))
                                .collect();
                        });
                        (guild, Some(slot.room.clone()), !slot.speak, None)
                    }
                    Command::Leave(guild, sent) => (guild, None, true, Some(sent)),
                };
            return (
                json!({"op":4,"d":{"guild_id":guild,"channel_id":room,"self_mute":mute,"self_deaf":false}}),
                sent,
            );
        }
    }
}

fn valid_endpoint(endpoint: &str) -> bool {
    // Discord names other ports than 443 too, and the connection must use it.
    let host = match endpoint.split_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok_and(|p| p > 0) => host,
        Some(_) => return false,
        None => endpoint,
    };
    host.ends_with(".discord.media")
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
}

impl Drop for Gateway {
    fn drop(&mut self) {
        *self.account.state.lock().unwrap() = State::default();
    }
}

struct Lease {
    account: Arc<Account>,
    guild: String,
    id: Uuid,
    released: CancellationToken,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.account.state.lock().unwrap();
        if let Some(g) = state.guilds.get_mut(&self.guild) {
            if g.active.as_ref().is_some_and(|s| s.id == self.id) {
                let slot = g.active.take().unwrap();
                if slot.sent
                    && self
                        .account
                        .commands
                        .send(Command::Leave(self.guild.clone(), self.released.clone()))
                        .is_ok()
                {
                    return;
                }
            }
        }
        self.released.cancel();
    }
}

struct Control {
    begin: CancellationToken,
    stop: CancellationToken,
    released: CancellationToken,
}

impl Drop for Control {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[async_trait]
impl CallControl for Control {
    fn begin(&self) {
        self.begin.cancel();
    }
    async fn leave(&self) {
        self.stop.cancel();
        self.released.cancelled().await;
    }
}

fn number(value: &str) -> ImResult<NonZeroU64> {
    value.parse().map_err(|_| ImError::Unsupported)
}

impl Snapshot {
    fn info(&self, lease: &Lease, room: &str) -> ImResult<Option<ConnectionInfo>> {
        let (Some(session), Some((host, token))) = (&self.session, &self.server) else {
            return Ok(None);
        };
        Ok(Some(ConnectionInfo {
            channel_id: number(room)?.into(),
            guild_id: number(&lease.guild)?.into(),
            user_id: number(&lease.account.bot)?.into(),
            endpoint: host.clone(),
            session_id: session.clone(),
            token: token.clone(),
        }))
    }
}

#[async_trait]
impl CallAccess for Voice {
    fn capabilities(&self) -> CallCapabilities {
        CallCapabilities {
            can_join: true,
            join_via: &[JoinVia::Channel],
            speakers: Speakers::Separate,
            audio: true,
            transcript: false,
            can_speak: true,
        }
    }

    async fn find_current(&self, source: &ChatTarget, sender: &str) -> ImResult<Option<CallRef>> {
        let Some(account) = self.account(source) else {
            return Ok(None);
        };
        let state = account.state.lock().unwrap();
        Ok(state.current(source, sender).map(|(_, room)| CallRef {
            target: source.clone(),
            requester: sender.into(),
            call_id: room.into(),
            via: JoinVia::Channel,
        }))
    }

    async fn join(
        &self,
        call: &CallRef,
        speak: bool,
        cancel: CancellationToken,
    ) -> ImResult<Connection> {
        let account = self.account(&call.target).ok_or(ImError::Unsupported)?;
        let (updates, mut rx) = watch::channel(Snapshot {
            online: true,
            ..Default::default()
        });
        let id = Uuid::new_v4();
        let guild = {
            let mut state = account.state.lock().unwrap();
            let (guild, room) = state
                .current(&call.target, &call.requester)
                .ok_or(ImError::Unsupported)?;
            if cancel.is_cancelled() || call.via != JoinVia::Channel || room != call.call_id {
                return Err(ImError::Unsupported);
            }
            let guild = guild.to_owned();
            let g = state.guilds.get_mut(&guild).unwrap();
            if g.active.is_some() || g.members.contains_key(&account.bot) {
                return Err(ImError::Unsupported);
            }
            g.active = Some(Slot {
                id,
                room: call.call_id.clone(),
                requester: call.requester.clone(),
                sent: false,
                speak,
                updates,
            });
            guild
        };
        let lease = Lease {
            account,
            guild,
            id,
            released: CancellationToken::new(),
        };
        lease
            .account
            .commands
            .send(Command::Join(lease.guild.clone(), id))
            .map_err(|_| ImError::Unsupported)?;
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ImError::Unsupported),
                result = rx.changed() => result.map_err(|_| ImError::Unsupported)?,
            }
            let snapshot = rx.borrow_and_update();
            if snapshot.removed {
                eprintln!("[IM Discord] the bot was moved, unmuted or removed while joining");
            }
            if snapshot.removed
                || snapshot.empty
                || !snapshot.online
                || !snapshot.members.contains_key(&call.requester)
            {
                return Err(ImError::Unsupported);
            }
            if snapshot.info(&lease, &call.call_id)?.is_some() {
                break;
            }
        }
        let (tx, events) = mpsc::channel(1024);
        let begin = CancellationToken::new();
        let control = Control {
            begin: begin.clone(),
            stop: cancel.clone(),
            released: lease.released.clone(),
        };
        let room = call.call_id.clone();
        let (speaker, answers) = media::Speaker::new(rx.clone());
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => (),
                _ = async {
                    begin.cancelled().await;
                    media::run(&lease, room, rx, tx, speak.then_some(answers)).await;
                } => (),
            }
            drop(lease);
        });
        Ok(Connection {
            events,
            control: Box::new(control),
            speaker: speak.then(|| Arc::new(speaker) as Arc<dyn CallSpeaker>),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calls::{EndReason, Event};

    #[tokio::test]
    async fn null_endpoint_pauses_and_moves_or_last_human_leaving_end_without_rejoin() {
        for good in ["mock.discord.media", "mock.discord.media:443", "c-lax12-ab.discord.media:2053"] {
            assert!(valid_endpoint(good), "{good}");
        }
        for bad in ["mock.discord.media:", "mock.discord.media:0", "mock.discord.media:x", "mock.discord.media:443/a"] {
            assert!(!valid_endpoint(bad), "{bad}");
        }
        assert!(!valid_endpoint("mock.discord.media.invalid"));
        assert!(!valid_endpoint("user@mock.discord.media"));
        for moved in [true, false] {
            let speak = moved;
            let access = Voice::default();
            let mut gateway = access.attach("11");
            gateway.dispatch("READY", &json!({}));
            gateway.dispatch("GUILD_CREATE",&json!({"id":"12","members":[{"user":{"id":"89","bot":true}}],
                "voice_states":[{"channel_id":"77","user_id":"88"},{"channel_id":"77","user_id":"89"}]}));
            gateway.dispatch(
                "MESSAGE_CREATE",
                &json!({"guild_id":"12","channel_id":"33"}),
            );
            let target = ChatTarget {
                channel_id: "discord".into(),
                account_id: "11".into(),
                chat_id: "22".into(),
                thread_id: Some("33".into()),
            };
            assert!(access.find_current(&target, "89").await.unwrap().is_none());
            let call = access.find_current(&target, "88").await.unwrap().unwrap();
            let (conn, ()) = tokio::join!(access.join(&call, speak, CancellationToken::new()), async {
                let join = gateway.command().await.0;
                assert_eq!(join["d"]["channel_id"], "77");
                assert_eq!(join["d"]["self_mute"], !speak);
                gateway.dispatch("VOICE_STATE_UPDATE",&json!({"guild_id":"12","user_id":"11","session_id":"fixture","channel_id":"77","self_mute":!speak,"suppress":true}));
                gateway.dispatch(
                    "VOICE_SERVER_UPDATE",
                    &json!({"guild_id":"12","endpoint":"mock.discord.media","token":"fixture"}),
                );
            });
            let mut conn = conn.unwrap();
            assert_eq!(conn.speaker.is_some(), speak);
            if let Some(speaker) = &conn.speaker {
                let (_audio, silent) = mpsc::channel(1);
                let answer = speaker.play(silent, CancellationToken::new()).await;
                assert!(answer.is_err(), "no permission to speak here");
            }
            // Never start a media socket in the test. Invalidate the endpoint before begin.
            gateway.dispatch(
                "VOICE_SERVER_UPDATE",
                &json!({"guild_id":"12","endpoint":null}),
            );
            conn.control.begin();
            assert!(matches!(
                conn.events.recv().await.unwrap().kind,
                Event::Reconnecting
            ));
            gateway.offline();
            assert!(access.find_current(&target, "88").await.unwrap().is_none());
            gateway.dispatch("RESUMED", &json!({}));
            gateway.dispatch("VOICE_STATE_UPDATE",&json!({"guild_id":"12","user_id":if moved {"11"} else {"88"},"channel_id":"78","self_mute":true}));
            let reason = loop {
                if let Event::Ended(reason) = conn.events.recv().await.unwrap().kind {
                    break reason;
                }
            };
            assert!(matches!(
                (moved, reason),
                (true, EndReason::Removed) | (false, EndReason::Empty)
            ));
            let (leave, sent) = gateway.command().await;
            assert!(leave["d"]["channel_id"].is_null());
            sent.unwrap().cancel();
            conn.control.leave().await;
            assert!(gateway.commands.is_empty());
        }
    }
}
