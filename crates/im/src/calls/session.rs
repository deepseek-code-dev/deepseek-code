use super::audio::Track;
use super::recording::Recording;
use super::transcript::{publish, Quotes, Transcript, Update};
use super::voice::{Assistant, Chat, Heard, Outcome};
use super::*;
use crate::agent_port::CallContext;
use crate::channel::{ImChannel, InboundMessage, OutboundMessage};
use crate::hub::ImHub;
use crate::i18n::t;
use crate::router::RouteOutcome;
use crate::ImError;
use futures::{future::BoxFuture, stream::FuturesUnordered, StreamExt};
use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tokio::time::{interval, timeout, Duration, Instant};

const JOIN_WAIT: Duration = Duration::from_secs(25);
const ASR_DRAIN: Duration = Duration::from_secs(30);
const DRAIN: Duration = Duration::from_secs(5);
// Leave, final thread delivery, stop notice and a scheduling margin.
pub const CHANNEL_STOP_WAIT: Duration =
    Duration::from_secs(ASR_DRAIN.as_secs() + 4 * DRAIN.as_secs());
fn decode_warning() -> &'static str {
    t(
        "I receive voice but cannot decode it. Send \"@bot leave\", then join again.",
        "收到语音但无法解码。请发送 @机器人 leave，再重新加入。",
    )
}

struct Active {
    target: ChatTarget,
    session: String,
    stop: CancellationToken,
    closed: CancellationToken,
    quotes: Quotes,
    chat: Arc<Chat>,
}

#[derive(Default)]
struct Registry {
    active: HashMap<String, Active>,
    stopped: HashSet<String>,
    /// Notes of finished calls that the model has not been given yet.
    ended: VecDeque<(ChatTarget, String, Quotes)>,
}

const MAX_ENDED: usize = 16;

#[derive(Default)]
pub(crate) struct Calls {
    registry: Mutex<Registry>,
    engine: Mutex<Option<Arc<dyn Transcriber>>>,
    voice: Mutex<Option<Arc<dyn VoiceEngine>>>,
}

/// The bot's own track, next to one per participant.
const ASSISTANT: &str = "assistant";

fn parent(target: &ChatTarget) -> ChatTarget {
    ChatTarget {
        thread_id: None,
        ..target.clone()
    }
}

fn no_call() -> &'static str {
    t(
        "There is no call in progress here.",
        "这里没有进行中的通话。",
    )
}

fn chat_started() -> &'static str {
    t(
        "The AI answers everything said by whoever sent start_chat. End: \"@bot stop_chat\".",
        "AI 会回答发送 start_chat 的人说的每句话。结束：@机器人 stop_chat。",
    )
}

fn chat_stopped() -> &'static str {
    t(
        "Chat is off. Say my name to ask something.",
        "聊天已关闭。叫我的名字仍可提问。",
    )
}

impl Calls {
    pub fn set_engine(&self, engine: Arc<dyn Transcriber>) {
        *self.engine.lock().unwrap() = Some(engine);
    }

    pub fn set_voice(&self, voice: Arc<dyn VoiceEngine>) {
        *self.voice.lock().unwrap() = Some(voice);
    }

    pub fn start_channel(&self, channel: &str) {
        self.registry.lock().unwrap().stopped.remove(channel);
    }

    pub async fn stop_channel(&self, channel: &str) {
        let closed: Vec<_> = {
            let mut registry = self.registry.lock().unwrap();
            // Don't admit a new join while the monitor is still needed for leave.
            registry.stopped.insert(channel.to_owned());
            registry
                .active
                .values()
                .filter(|c| c.target.channel_id == channel)
                .map(|c| {
                    c.stop.cancel();
                    c.closed.clone().cancelled_owned()
                })
                .collect()
        };
        let _ = timeout(CHANNEL_STOP_WAIT, futures::future::join_all(closed)).await;
    }

    pub fn quote(&self, target: &ChatTarget, session: &str) -> Option<String> {
        let registry = self.registry.lock().unwrap();
        let active = registry
            .active
            .get(&parent(target).conversation_key())
            .map(|c| (&c.target, &c.session, &c.quotes));
        let ended = registry.ended.iter().map(|(t, s, q)| (t, s, q));
        let texts: Vec<_> = ended
            .chain(active)
            .filter(|(t, s, _)| *t == target && *s == session)
            .filter_map(|(_, _, quotes)| quotes.take())
            .collect();
        (!texts.is_empty()).then(|| texts.join("\n"))
    }

    pub async fn command(
        &self,
        hub: &ImHub,
        ch: Arc<dyn ImChannel>,
        msg: &InboundMessage,
    ) -> ImResult<()> {
        let target = &msg.target;
        let reply = |s: &str| ch.send(&msg.target, OutboundMessage::text(s.to_owned()));
        let (permitted, limits, talk) = hub
            .state()
            .read(|s| {
                (
                    s.settings.names_sender(&target.channel_id, &msg.sender_id),
                    s.settings.call_limits,
                    s.settings.call_voice.clone(),
                )
            })
            .await;
        let Some(access) = ch.calls() else {
            reply(t(
                "This channel or build cannot join calls.",
                "此渠道或当前构建不支持加入通话。",
            ))
            .await?;
            return Ok(());
        };
        let caps = access.capabilities();
        if !permitted || !msg.is_group || !msg.mentioned_bot {
            reply(t("Only allowed users can send \"@bot join\" or \"@bot leave\", and only in a text channel.", "仅允许白名单用户在文字频道明确 @机器人 join 或 leave。")).await?;
            return Ok(());
        }
        let key = parent(target).conversation_key();
        let command = Command::parse(&msg.text).unwrap_or(Command::Join);
        let chats = matches!(command, Command::StartChat | Command::StopChat);
        if chats {
            let active = self
                .registry
                .lock()
                .unwrap()
                .active
                .get(&key)
                .filter(|call| target.thread_id.is_none() || target == &call.target)
                .map(|call| call.chat.clone());
            let on = command == Command::StartChat;
            if let Some(chat) = active {
                chat.set(&msg.sender_id, on);
                reply(if !on {
                    chat_stopped()
                } else if chat.ready.load(Ordering::SeqCst) {
                    chat_started()
                } else {
                    t("This call is still connecting, or I can only listen in it. If I can answer aloud, the notice in the channel says so, and chat is on.",
                      "通话还在连接，或者我在这次通话中只能听。如果能出声回答，频道公告里会写明，并且聊天已开启。")
                })
                .await?;
                return Ok(());
            }
            if !on {
                reply(no_call()).await?;
                return Ok(());
            }
            // Without a call, join one and chat in it.
        }
        if command == Command::Leave {
            let stopped = self
                .registry
                .lock()
                .unwrap()
                .active
                .get(&key)
                .is_some_and(|call| {
                    if target.thread_id.is_some() && target != &call.target {
                        return false;
                    }
                    call.stop.cancel();
                    true
                });
            if !stopped {
                reply(no_call()).await?;
            }
            return Ok(());
        }
        if !caps.can_join
            || !caps.join_via.contains(&JoinVia::Channel)
            || !(caps.audio || caps.transcript)
        {
            reply(t(
                "This channel cannot join the call you are in.",
                "当前渠道不支持按所在频道加入通话。",
            ))
            .await?;
            return Ok(());
        }
        if limits.seconds == 0 || limits.bytes < 1024 {
            reply(t(
                "Calls are turned off, or the recording limit on this computer is too low.",
                "通话已禁用或本机录音限额不足。",
            ))
            .await?;
            return Ok(());
        }
        let opened;
        let target = if target.thread_id.is_some() {
            target
        } else {
            // Don't leave an empty thread behind for a call that cannot start.
            if self.registry.lock().unwrap().active.contains_key(&key) {
                reply(t(
                    "This text channel already has a call, or is joining one.",
                    "此文字频道已有通话或正在加入。",
                ))
                .await?;
                return Ok(());
            }
            if access.find_current(target, &msg.sender_id).await?.is_none() {
                reply(t(
                    "Join a voice channel in this server first, then send \"@bot join\".",
                    "请先进入本服务器的语音频道，再发送 @机器人 join。",
                ))
                .await?;
                return Ok(());
            }
            let name = chrono::Local::now()
                .format(t("Call notes %m-%d %H:%M", "通话记录 %m-%d %H:%M"))
                .to_string();
            let Ok(thread) = ch.open_thread(msg, &name).await else {
                reply(t("I could not create a thread; I may lack the Create Public Threads permission. Create one yourself: hover over the message you just sent, choose … → Create Thread, then send \"@bot join\" in that thread.", "我没能自动新建线程，可能缺少 Create Public Threads（创建公共线程）权限。请手动创建线程：把鼠标移到你刚发的消息上，点 … → Create Thread，再到线程里发送 @机器人 join。")).await?;
                return Ok(());
            };
            // The call continues the session people chose in this channel.
            if let Some(binding) = hub.state().get_binding(&target.conversation_key()).await {
                hub.state()
                    .set_binding(crate::state::SessionBinding {
                        conversation_key: thread.conversation_key(),
                        updated_at: chrono::Utc::now(),
                        ..binding
                    })
                    .await?;
            }
            opened = thread;
            &opened
        };
        let RouteOutcome::Prompt {
            session_id,
            workspace_path,
            ..
        } = hub.call_route(target).await?
        else {
            return Ok(());
        };
        let stop = CancellationToken::new();
        let closed = CancellationToken::new();
        let quotes = Quotes::default();
        let chat = Arc::new(Chat::default());
        chat.set(&msg.sender_id, chats);
        let occupied = {
            let mut registry = self.registry.lock().unwrap();
            if registry.stopped.contains(&target.channel_id) {
                return Ok(());
            }
            if registry.active.contains_key(&key) {
                true
            } else {
                registry.active.insert(
                    key.clone(),
                    Active {
                        target: target.clone(),
                        session: session_id.clone(),
                        stop: stop.clone(),
                        closed: closed.clone(),
                        quotes: quotes.clone(),
                        chat: chat.clone(),
                    },
                );
                false
            }
        };
        if occupied {
            reply(t(
                "This text channel already has a call, or is joining one.",
                "此文字频道已有通话或正在加入。",
            ))
            .await?;
            return Ok(());
        }
        let request = Request {
            ch: ch.clone(),
            access,
            target: target.clone(),
            requester: msg.sender_id.clone(),
            caps,
            limits,
            stop,
            quotes: quotes.clone(),
            chat,
            chats,
            engine: self.engine.lock().unwrap().clone(),
            voice: self.voice.lock().unwrap().clone(),
            talk,
            workspace: workspace_path,
        };
        let mut announced = false;
        let result = request.run(hub, &session_id, &mut announced).await;
        let reason = match result {
            Ok(reason) => reason,
            Err(ImError::Io(e)) if e.kind() == std::io::ErrorKind::StorageFull => t(
                "the disk limit for recordings and notes was reached.",
                "已达到录音和记录的磁盘上限。",
            ),
            Err(ImError::Io(_)) => t(
                "the call files could not be saved safely.",
                "无法安全保存通话文件。",
            ),
            Err(_) => t(
                "the connection, recording or transcript failed.",
                "连接、录音或转写输出失败。",
            ),
        };
        eprintln!("[IM Call] {} ended: {reason}", target.channel_id);
        // Everyone saw the notice of a call that began. Of one that did not,
        // only the person who asked needs to know, in the thread they wrote in.
        let (place, text) = if announced {
            (
                parent(target),
                crate::tf!("Call ended: {reason}", "通话已停止：{reason}"),
            )
        } else {
            (
                target.clone(),
                crate::tf!("Did not join the call: {reason}", "没有加入通话：{reason}"),
            )
        };
        let _ = timeout(DRAIN, ch.send(&place, OutboundMessage::text(text))).await;
        {
            let mut registry = self.registry.lock().unwrap();
            registry.active.remove(&key);
            registry
                .ended
                .push_back((target.clone(), session_id, quotes));
            if registry.ended.len() > MAX_ENDED {
                registry.ended.pop_front();
            }
        }
        closed.cancel();
        Ok(())
    }
}

struct Request {
    ch: Arc<dyn ImChannel>,
    access: Arc<dyn CallAccess>,
    target: ChatTarget,
    requester: String,
    caps: CallCapabilities,
    limits: CallLimits,
    stop: CancellationToken,
    quotes: Quotes,
    chat: Arc<Chat>,
    chats: bool,
    engine: Option<Arc<dyn Transcriber>>,
    voice: Option<Arc<dyn VoiceEngine>>,
    talk: CallVoice,
    workspace: Option<std::path::PathBuf>,
}

impl Request {
    /// What spoken answers need. A call without them is still worth joining,
    /// so a failure only returns what to tell people.
    async fn talker(
        &self,
        hub: &ImHub,
        session: &str,
    ) -> Result<Option<(Arc<dyn Voice>, CallContext)>, &'static str> {
        let Some(engine) = self
            .voice
            .as_ref()
            .filter(|_| self.caps.can_speak && self.talk.enabled)
        else {
            return Ok(None);
        };
        let open = engine.open(&self.talk.voice, self.talk.speed);
        let voice = timeout(JOIN_WAIT, open).await.unwrap_or(Err(t(
            "Local speech took too long to load.",
            "本地语音加载超时。",
        )))?;
        let host = hub.agent();
        let mut context = host
            .call_context(session, self.workspace.as_deref())
            .await
            .map_err(|_| {
                t(
                    "This program cannot answer questions in a call.",
                    "此程序不支持在通话中回答。",
                )
            })?;
        if let Some(model) = &self.talk.model {
            context.session.model = model.clone();
        }
        Ok(Some((voice, context)))
    }

    async fn run(
        &self,
        hub: &ImHub,
        session: &str,
        announced: &mut bool,
    ) -> ImResult<&'static str> {
        let root = tokio::select! {
            _ = self.stop.cancelled() => return Ok(t("cancelled.", "已取消。")),
            root = hub.call_directory(session) => root?,
        };
        let mut online = None;
        if self.caps.audio && !self.caps.transcript {
            let Some(engine) = &self.engine else {
                return Ok(t(
                    "no call transcription engine is set up on this computer.",
                    "本机没有配置通话转写引擎。",
                ));
            };
            tokio::select! {
                biased;
                _ = self.stop.cancelled() => return Ok(t("cancelled.", "已取消。")),
                result = timeout(JOIN_WAIT, engine.prepare(self.talk.recognition)) => match result {
                    Ok(Ok(sent)) => online = sent,
                    Ok(Err(hint)) => return Ok(hint),
                    Err(_) => return Ok(t("the local transcription engine took too long to load.", "本地转写引擎加载超时。")),
                }
            }
        }
        let talker = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return Ok(t("cancelled.", "已取消。")),
            talker = self.talker(hub, session) => talker,
        };
        let mut joining = t(
            "Joining the call. This thread holds the notes; send \"@bot leave\" to stop.",
            "准备加入通话。此线程用于记录，发送 @机器人 leave 停止。",
        )
        .to_owned();
        if let Err(hint) = talker {
            eprintln!("[IM Call] no spoken answers: {hint}");
            joining.push_str(&crate::tf!(
                "\nI will only listen and cannot answer aloud. {hint}",
                "\n我只听不说，不能出声回答。{hint}"
            ));
        }
        let talker = talker.ok().flatten();
        let prepare = async {
            let Some(call) = self
                .access
                .find_current(&self.target, &self.requester)
                .await?
            else {
                return Ok(None);
            };
            if call.requester != self.requester
                || call.target != self.target
                || call.via != JoinVia::Channel
            {
                return Ok(None);
            }
            self.ch
                .send(&self.target, OutboundMessage::text(joining))
                .await?;
            let conn = self
                .access
                .join(&call, talker.is_some(), self.stop.child_token())
                .await?;
            ImResult::Ok(Some((call, conn)))
        };
        let (call, mut conn) = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return Ok(t("cancelled.", "已取消。")),
            result = timeout(JOIN_WAIT,prepare) => match result {
                Ok(Ok(Some(pair))) => pair,
                Ok(Ok(None)) => return Ok(t("join a voice channel in this server first.", "请先进入本服务器的语音频道。")),
                Ok(Err(error)) => {
                    eprintln!("[IM Call] join failed: {error}");
                    return Ok(t("could not join; check the voice channel and the bot's permissions.", "入会失败，请检查所在频道和权限。"));
                }
                Err(_) => return Ok(t("the voice server did not answer in time; try again later.", "等待语音服务器超时，请稍后重试。")),
            }
        };
        let mode = if !self.caps.audio {
            t("Saving the platform's transcript", "正在记录平台转写")
        } else {
            t("Recording and transcribing", "正在录音和转写")
        };
        let talker = talker.zip(conn.speaker.take());
        let mut announcement = crate::tf!(
            "{mode}; files stay on the bot's computer. Stop: \"@bot leave\".",
            "{mode}，文件仅保存在本机。停止：@机器人 leave。"
        );
        if let Some(service) = online {
            announcement.push_str(&crate::tf!(
                " Speech is sent to {service} for transcription.",
                "语音会发送给 {service} 转写。"
            ));
        }
        if talker.is_some() {
            let example = self.talk.example();
            announcement.push('\n');
            if self.chats {
                announcement.push_str(chat_started());
            } else {
                announcement.push_str(&crate::tf!(
                    "Allowed users can ask the AI aloud: “{example}”. To skip the name: \"@bot start_chat\".",
                    "白名单用户可以出声问 AI：“{example}”。不想叫名字：@机器人 start_chat。"
                ));
            }
        }
        let channel = parent(&self.target);
        *announced = tokio::select! {
            biased;
            _ = self.stop.cancelled() => false,
            sent = timeout(DRAIN,self.ch.send(&channel,OutboundMessage::text(announcement))) => matches!(sent,Ok(Ok(_))),
        };
        if !*announced || self.stop.is_cancelled() {
            self.leave(&mut conn).await;
            return Ok(t(
                "the public notice could not be posted, so nothing was recorded.",
                "未完成公开公告，不录音。",
            ));
        }
        let recording = match Recording::open(&root, self.limits.bytes) {
            Ok(recording) => recording,
            Err(err) => {
                self.leave(&mut conn).await;
                return Err(err);
            }
        };
        let (outcomes, spoken) = mpsc::channel(64);
        let listener = talker.map(|((voice, context), speaker)| {
            let (tx, heard) = mpsc::unbounded_channel();
            self.chat.ready.store(true, Ordering::SeqCst);
            let assistant = Assistant {
                chat: self.chat.clone(),
                channel: self.target.channel_id.clone(),
                settings: self.talk.clone(),
                state: hub.state().clone(),
                host: hub.agent(),
                context,
                voice,
                speaker,
                outcomes,
            };
            tokio::spawn(assistant.run(heard));
            tx
        });
        self.capture(&call, &mut conn, recording, listener, spoken)
            .await
    }

    async fn leave(&self, conn: &mut Connection) {
        self.stop.cancel();
        conn.events.close();
        let _ = timeout(DRAIN, conn.control.leave()).await;
    }

    async fn capture(
        &self,
        call: &CallRef,
        conn: &mut Connection,
        recording: Recording,
        listener: Option<mpsc::UnboundedSender<Heard>>,
        mut spoken: mpsc::Receiver<Outcome>,
    ) -> ImResult<&'static str> {
        let (tx, rx) = mpsc::channel(128);
        let notes = Transcript {
            quotes: self.quotes.clone(),
            updates: tx,
            spans: Default::default(),
            finalized: Default::default(),
        };
        let mut s = CallSession::new(self.caps, recording, notes, self.engine.clone());
        s.listener = listener;
        let output = publish(self.ch.clone(), self.target.clone(), rx);
        tokio::pin!(output);
        let mut tick = interval(Duration::from_secs(1));
        let deadline = tokio::time::sleep(Duration::from_secs(self.limits.seconds));
        tokio::pin!(deadline);
        conn.control.begin();
        s.clock = Instant::now();
        let mut output_failed = false;
        let result = loop {
            let outcome = tokio::select! {
                biased;
                _ = self.stop.cancelled() => break Ok(t("asked to stop.", "已收到停止请求。")),
                _ = &mut deadline => break Ok(t("the time limit was reached.", "已达到时长上限。")),
                _ = &mut output => {output_failed=true;break Ok(t("the text thread is not available.", "文字线程不可用。"));},
                result = s.closing.next(), if !s.closing.is_empty() => s.completed(result.unwrap()).map(|_| None),
                _ = tick.tick() => s.poll(),
                Some(outcome) = spoken.recv() => s.spoken(outcome).map(|()| None),
                event = conn.events.recv() => match event {
                    None => break Ok(t("the connection was closed.", "连接已关闭。")),
                    Some(e) if e.call_id == call.call_id => s.accept(e),
                    _ => continue,
                },
            };
            match outcome {
                Ok(None) => (),
                Ok(Some(reason)) => break Ok(reason),
                Err(err) => break Err(err),
            }
        };
        // No listener means no more questions, and ends an answer.
        s.listener = None;
        // Stop receiving immediately. Seal WAV headers before waiting for any
        // model or network operation; only the JSONL file is still needed.
        let ((), finish) = tokio::join!(self.leave(conn), async {
            s.recording.close_audio()?;
            s.sealed = true;
            let _ = timeout(Duration::from_secs(3), async {
                while let Some(outcome) = spoken.recv().await {
                    s.spoken(outcome)?;
                }
                ImResult::Ok(())
            })
            .await;
            let drain = s.drain();
            tokio::pin!(drain);
            tokio::select! {
                done = &mut drain => done,
                _ = &mut output, if !output_failed => {
                    output_failed = true;
                    drain.await
                }
            }
        });
        let result = result.and_then(|reason| finish.map(|()| reason));
        let reason = match &result {
            Ok(reason) => *reason,
            Err(ImError::Io(err)) if err.kind() == std::io::ErrorKind::StorageFull => {
                t("disk limit", "磁盘上限")
            }
            Err(_) => t("recording failed", "记录失败"),
        };
        let closed = s.recording.close(reason);
        drop(s.notes);
        if !output_failed {
            let _ = timeout(DRAIN, output).await;
        }
        closed?;
        result
    }
}

struct Completed {
    key: String,
    name: Option<String>,
    epoch: u64,
    start_ms: u64,
    end_ms: u64,
    segments: ImResult<Vec<Segment>>,
}

struct CallSession {
    caps: CallCapabilities,
    engine: Option<Arc<dyn Transcriber>>,
    recording: Recording,
    notes: Transcript,
    generation: Option<u64>,
    sequence: Option<u64>,
    people: HashMap<String, Participant>,
    bindings: HashMap<u32, String>,
    tracks: HashMap<String, Track>,
    closing: FuturesUnordered<BoxFuture<'static, Completed>>,
    gap_warned: Option<Instant>,
    reconnect: Option<Instant>,
    undecoded: u64,
    /// Since when someone should be heard on a connection that has not
    /// brought any audio yet.
    activity: Option<Instant>,
    heard: bool,
    warned: Option<Instant>,
    listener: Option<mpsc::UnboundedSender<Heard>>,
    /// Started with the platform's media clock.
    clock: Instant,
    own: Option<Track>,
    answers: u64,
    sealed: bool,
}

impl CallSession {
    fn new(
        caps: CallCapabilities,
        recording: Recording,
        notes: Transcript,
        engine: Option<Arc<dyn Transcriber>>,
    ) -> Self {
        Self {
            caps,
            recording,
            notes,
            engine,
            generation: None,
            sequence: None,
            people: HashMap::new(),
            bindings: HashMap::new(),
            tracks: HashMap::new(),
            closing: FuturesUnordered::new(),
            gap_warned: None,
            reconnect: None,
            undecoded: 0,
            activity: None,
            heard: false,
            warned: None,
            listener: None,
            clock: Instant::now(),
            own: None,
            answers: 0,
            sealed: false,
        }
    }

    fn now(&self) -> u64 {
        self.clock.elapsed().as_millis() as u64
    }

    fn spoken(&mut self, outcome: Outcome) -> ImResult<()> {
        match outcome {
            Outcome::Audio(_) if self.sealed => (),
            Outcome::Audio(pcm) => {
                let now = self.now();
                let own = match &mut self.own {
                    Some(own) => own,
                    none => none.insert(Track::new(VOICE_HZ)?),
                };
                // An answer is handed over up to half a second ahead of itself.
                let gap = now.saturating_sub(own.end_ms);
                let start = if gap > 800 { now } else { own.end_ms };
                if gap > 800 && own.end_ms > 0 {
                    self.recording
                        .line(json!({"gap_ms":gap,"track":ASSISTANT,"at_ms":now}))?;
                }
                let samples = own.convert(VOICE_HZ, 1, &pcm)?;
                own.end_ms = start + samples.len() as u64 / 16;
                self.recording.audio(ASSISTANT, start, &samples)?;
            }
            Outcome::Said(said) => {
                let end_ms = self.now();
                let lasted = said.played.speech_ms + said.played.gaps_ms;
                self.recording.line(json!({"spoken_answer":{
                    "asker":said.asker,"question":said.question,"interrupted":said.interrupted,
                    "waited_ms":said.waited_ms,"speech_ms":said.played.speech_ms,"gaps_ms":said.played.gaps_ms}}))?;
                self.answers += 1;
                if let Some(engine) = &self.engine {
                    engine.said(&said.text);
                }
                let mut text = said.text;
                if said.interrupted {
                    text.push_str(t(" (interrupted)", "（被打断）"));
                }
                let segment = Segment {
                    id: self.answers.to_string(),
                    start_ms: end_ms.saturating_sub(lasted),
                    end_ms,
                    phase: Phase::Final,
                    text,
                };
                self.notes.record(
                    &mut self.recording,
                    ASSISTANT,
                    0,
                    t("AI assistant", "AI 助手"),
                    segment,
                )?;
            }
            Outcome::Failed(message) => {
                let _ = self.notes.updates.try_send(Update::Warning(message));
            }
        }
        Ok(())
    }

    fn check(&mut self) -> ImResult<Option<&'static str>> {
        if self
            .reconnect
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(30))
        {
            return Ok(Some(t("reconnecting took too long.", "重连超时。")));
        }
        // A few packets without audio are normal around the start and the end
        // of speech; a second of them in a row is not.
        let undecodable = self.undecoded >= 50;
        // Discord can signal a speaker who only has the microphone open, and a
        // broken encrypted session can look the same.
        let unheard = !self.heard
            && self
                .activity
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(30));
        if (undecodable || unheard)
            && self
                .warned
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
        {
            let _ = self.notes.updates.try_send(Update::Warning(if undecodable {
                decode_warning()
            } else {
                t(
                    "I have not heard anyone yet. If you are speaking, send \"@bot leave\", then join again.",
                    "还没有听到声音。如果您正在说话，请发送 @机器人 leave，再重新加入。",
                )
            }));
            self.warned = Some(Instant::now());
            // Say once per connection that nobody was heard.
            self.heard |= unheard;
            self.undecoded = 0;
        }
        Ok(None)
    }

    fn record(
        &mut self,
        key: &str,
        epoch: u64,
        segments: Vec<Segment>,
        original_name: Option<&str>,
    ) -> ImResult<()> {
        for segment in segments {
            if matches!(segment.phase, Phase::Final | Phase::SpeechEnd) {
                if let Some(track) = self.tracks.get_mut(key).filter(|t| t.epoch == epoch) {
                    track.pending_ms = track.pending_ms.max(segment.end_ms.min(track.end_ms));
                }
            }
            let id = if key == "mixed" {
                self.notes
                    .label(segment.start_ms, segment.end_ms)
                    .unwrap_or(t("Unknown or several people", "未知或多人"))
            } else {
                key
            };
            let name = original_name
                .or_else(|| self.people.get(id).and_then(|p| p.name.as_deref()))
                .unwrap_or(id)
                .to_string();
            if let Some(listener) = &self.listener {
                let repeated = (key.to_owned(), epoch, segment.id.clone());
                if segment.phase == Phase::SpeechEnd || !self.notes.finalized.contains(&repeated) {
                    // Mixed audio has no participant, so nobody can ask in it.
                    let person = self.people.get(key).filter(|p| !p.bot);
                    let _ = listener.send(Heard {
                        asker: person.and_then(|p| p.sender_id.clone()),
                        name: name.clone(),
                        turn: (epoch, segment.id.clone()),
                        segment: segment.clone(),
                    });
                }
            }
            self.notes
                .record(&mut self.recording, key, epoch, &name, segment)?;
        }
        Ok(())
    }

    fn closed(&mut self, key: &str, at: u64) {
        let Some(track) = self.tracks.get_mut(key) else {
            return;
        };
        if !track.closed() {
            return;
        }
        let epoch = track.epoch;
        let person = self.people.get(key).filter(|p| !p.bot);
        if let Some(listener) = &self.listener {
            let _ = listener.send(Heard {
                asker: person.and_then(|p| p.sender_id.clone()),
                name: key.to_owned(),
                turn: (epoch, String::new()),
                segment: Segment {
                    id: String::new(),
                    start_ms: at,
                    end_ms: at,
                    phase: Phase::Unheard,
                    text: String::new(),
                },
            });
        }
    }

    fn transcription_gap(&mut self, key: &str, epoch: u64, start: u64, end: u64) -> ImResult<()> {
        self.recording
            .line(json!({"transcription_gap":true,"track":key,"epoch":epoch,
            "start_ms":start,"end_ms":end}))?;
        let warn = self
            .gap_warned
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
        if warn {
            self.gap_warned = Some(Instant::now());
        }
        self.notes.gap(key, epoch, warn);
        Ok(())
    }

    fn recognized(&mut self, key: &str, result: ImResult<Vec<Segment>>) -> ImResult<()> {
        let track = self.tracks.get_mut(key).unwrap();
        let epoch = track.epoch;
        match result {
            Ok(lines) => self.record(key, epoch, lines, None),
            Err(_) => {
                track.cancel_recognition();
                let (start, end) = (track.pending_ms, track.end_ms);
                self.transcription_gap(key, epoch, start, end)
            }
        }
    }

    fn finish(&mut self, key: &str) -> ImResult<()> {
        if let Some(track) = self.tracks.get_mut(key) {
            let epoch = track.epoch;
            if let Some(mut stream) = track.finish() {
                let (start_ms, end_ms) = (track.pending_ms, track.end_ms);
                if self.closing.len() >= 128 {
                    stream.cancel();
                    return self.transcription_gap(key, epoch, start_ms, end_ms);
                }
                let name = self.people.get(key).and_then(|p| p.name.clone());
                let key = key.to_owned();
                // A slow final decode must not stall capture on the other tracks.
                self.closing.push(Box::pin(async move {
                    let segments = timeout(ASR_DRAIN, stream.finish())
                        .await
                        .unwrap_or(Err(ImError::Unsupported));
                    if segments.is_err() {
                        stream.cancel();
                    }
                    Completed {
                        key,
                        name,
                        epoch,
                        start_ms,
                        end_ms,
                        segments,
                    }
                }));
            }
        }
        Ok(())
    }

    fn completed(&mut self, done: Completed) -> ImResult<()> {
        match done.segments {
            Ok(lines) => self.record(&done.key, done.epoch, lines, done.name.as_deref()),
            Err(_) => self.transcription_gap(&done.key, done.epoch, done.start_ms, done.end_ms),
        }
    }

    fn poll(&mut self) -> ImResult<Option<&'static str>> {
        for key in self.tracks.keys().cloned().collect::<Vec<_>>() {
            let result = self.tracks.get_mut(&key).unwrap().poll();
            self.recognized(&key, result)?;
        }
        self.check()
    }

    async fn drain(&mut self) -> ImResult<()> {
        self.finish_all()?;
        while let Some(done) = self.closing.next().await {
            self.completed(done)?;
        }
        Ok(())
    }

    fn finish_all(&mut self) -> ImResult<()> {
        for key in self.tracks.keys().cloned().collect::<Vec<_>>() {
            self.finish(&key)?;
        }
        Ok(())
    }

    fn audio(&mut self, key: &str, at: u64, rate: u32, channels: u16, pcm: &[i16]) -> ImResult<()> {
        if !self.tracks.contains_key(key) {
            self.tracks.insert(key.to_owned(), Track::new(rate)?);
        }
        let prev = self.tracks[key].end_ms;
        let gap = at.saturating_sub(prev);
        if prev > 0 && gap >= 800 {
            self.finish(key)?;
            self.recording
                .line(json!({"gap_ms":gap,"track":key,"at_ms":at}))?;
        }
        let track = self.tracks.get_mut(key).unwrap();
        let start = if prev > 0 && gap < 800 { prev } else { at };
        let mut samples = vec![0; (at.saturating_sub(start) * 16) as usize];
        samples.extend(track.convert(rate, channels, pcm)?);
        track.end_ms = start + samples.len() as u64 / 16;
        self.recording.audio(key, start, &samples)?;
        if !self.caps.transcript {
            if let Some(engine) = &self.engine {
                let result = track.push(engine.as_ref(), start, &samples);
                let silent = track.silent();
                self.recognized(key, result)?;
                if silent {
                    self.finish(key)?;
                }
            }
        }
        Ok(())
    }

    fn accept(&mut self, e: CallEvent) -> ImResult<Option<&'static str>> {
        if self.generation.is_some_and(|g| g > e.generation) {
            return Ok(None);
        }
        if self.generation != Some(e.generation) {
            self.finish_all()?;
            self.bindings.clear();
            self.undecoded = 0;
            self.activity = None;
            self.heard = false;
            self.sequence = None;
            self.generation = Some(e.generation);
        }
        if self.sequence.is_some_and(|s| s >= e.sequence) {
            return Ok(None);
        }
        self.sequence = Some(e.sequence);
        match e.kind {
            Event::Connected => self.reconnect = None,
            Event::Reconnecting => {
                self.reconnect.get_or_insert_with(Instant::now);
                self.finish_all()?;
                self.bindings.clear();
            }
            Event::Participants(list) => {
                if !list.iter().any(|p| !p.bot) {
                    return Ok(Some(t("nobody is left in the call.", "已无真人参与。")));
                }
                self.people = list.into_iter().map(|p| (p.id.clone(), p)).collect();
            }
            Event::Joined(p) => {
                self.people.insert(p.id.clone(), p);
            }
            Event::Left(id) => {
                self.finish(&id)?;
                self.bindings.retain(|_, p| p != &id);
                self.people.remove(&id);
                if !self.people.values().any(|p| !p.bot) {
                    return Ok(Some(t("nobody is left in the call.", "已无真人参与。")));
                }
            }
            Event::Bind { track, participant } => {
                self.bindings.insert(track, participant);
            }
            Event::VoiceActivity => {
                self.activity.get_or_insert_with(Instant::now);
            }
            Event::Silence { track } => {
                if self.caps.speakers != Speakers::Separate {
                    self.finish("mixed")?;
                } else if let Some(key) = self.bindings.get(&track).cloned() {
                    self.finish(&key)?;
                    self.closed(&key, e.at_ms);
                }
            }
            Event::Gap { track } => {
                if let Some(key) = self.bindings.get(&track).cloned() {
                    self.finish(&key)?;
                }
                self.recording
                    .line(json!({"lost_track":track,"at_ms":e.at_ms}))?;
            }
            Event::Reception { packets, decoded } => {
                self.undecoded = if decoded > 0 {
                    self.heard = true;
                    0
                } else {
                    if packets > 0 {
                        self.activity.get_or_insert_with(Instant::now);
                    }
                    self.undecoded.saturating_add(packets)
                };
                return self.check();
            }
            Event::Audio {
                track,
                participant,
                rate_hz,
                channels,
                pcm,
            } if self.caps.audio && self.reconnect.is_none() => {
                let key = match self.caps.speakers {
                    Speakers::Separate => {
                        let Some(id) = participant.or_else(|| self.bindings.get(&track).cloned())
                        else {
                            return Ok(None);
                        };
                        if !self.people.get(&id).is_some_and(|p| !p.bot) {
                            return Ok(None);
                        }
                        id
                    }
                    _ => "mixed".to_owned(),
                };
                self.audio(&key, e.at_ms, rate_hz, channels, &pcm)?;
            }
            Event::SpeakerSpan {
                start_ms,
                end_ms,
                participant,
            } => {
                if self.notes.spans.len() >= 256 {
                    self.notes.spans.pop_front();
                }
                self.notes.spans.push_back((start_ms, end_ms, participant));
            }
            Event::Transcript {
                participant,
                segment,
            } if self.caps.transcript => self.record(
                participant.as_deref().unwrap_or("mixed"),
                0,
                vec![segment],
                None,
            )?,
            Event::Ended(reason) => {
                return Ok(Some(match reason {
                    EndReason::Disconnected => t("the connection was lost.", "连接已断开。"),
                    EndReason::Removed => t("removed from the call.", "已被移出通话。"),
                    EndReason::Empty => t("nobody is left in the call.", "已无真人参与。"),
                    EndReason::Failed => t("the voice connection failed.", "语音连接失败。"),
                }))
            }
            _ => (),
        }
        Ok(None)
    }
}
