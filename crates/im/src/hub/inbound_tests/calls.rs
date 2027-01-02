use super::*;
use crate::calls::{voice::SIGN_FRAMES, *};
use crate::channel::{ChannelCapabilities, DeliveryReceipt};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex as SyncMutex;
use tokio::sync::Notify;

struct Fake {
    caps: CallCapabilities,
    fail: bool,
    events: SyncMutex<Option<mpsc::Receiver<CallEvent>>>,
    messages: SyncMutex<Vec<(ChatTarget, String)>>,
    announced: Arc<AtomicBool>,
    started: Arc<Notify>,
    left: Arc<AtomicBool>,
    joins: AtomicUsize,
    opened: AtomicUsize,
    faults: SyncMutex<VecDeque<Fault>>,
    cancelled: Arc<AtomicUsize>,
    delivery: SyncMutex<Delivery>,
    text_only: AtomicBool,
    played: Arc<SyncMutex<Vec<Vec<i16>>>>,
}

#[derive(Default)]
struct Delivery {
    failures: VecDeque<u16>,
    attempts: Vec<String>,
    posted: HashMap<String, DeliveryReceipt>,
}

struct Channel(Arc<Fake>);

#[async_trait]
impl ImChannel for Channel {
    fn id(&self) -> &'static str {
        "fake"
    }
    fn display_name(&self) -> &'static str {
        "fake"
    }
    fn capabilities(&self) -> ChannelCapabilities {
        Default::default()
    }
    fn calls(&self) -> Option<Arc<dyn CallAccess>> {
        if self.0.text_only.load(Ordering::SeqCst) {
            None
        } else {
            Some(self.0.clone())
        }
    }
    async fn open_thread(&self, msg: &InboundMessage, name: &str) -> ImResult<ChatTarget> {
        if self.0.fail {
            return Err(ImError::HttpStatus(403));
        }
        assert!(name.starts_with("通话记录 "));
        Ok(ChatTarget {
            thread_id: Some("thread".into()),
            ..msg.target.clone()
        })
    }
    fn new_delivery_nonce(&self) -> Option<String> {
        Some(uuid::Uuid::new_v4().to_string())
    }
    async fn status(&self) -> ChannelStatus {
        unreachable!()
    }
    async fn start(&self, _: mpsc::Sender<InboundEvent>, _: CancellationToken) -> ImResult<()> {
        unreachable!()
    }
    async fn disconnect(&self) -> ImResult<()> {
        Ok(())
    }
    async fn send(&self, target: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
        if msg.text.starts_with("正在") {
            assert!(target.thread_id.is_none());
            if self.0.fail {
                return Err(ImError::Unsupported);
            }
            self.0.announced.store(true, Ordering::SeqCst);
        }
        let (receipt, lost_reply) = {
            let mut delivery = self.0.delivery.lock().unwrap();
            let mut lost_reply = false;
            if let Some(nonce) = &msg.delivery_nonce {
                delivery.attempts.push(nonce.clone());
                if let Some(receipt) = delivery.posted.get(nonce) {
                    return Ok(receipt.clone());
                }
                match delivery.failures.pop_front() {
                    Some(0) => lost_reply = true,
                    Some(status) => return Err(ImError::HttpStatus(status)),
                    None => (),
                }
            }
            let mut sent = self.0.messages.lock().unwrap();
            sent.push((target.clone(), msg.text));
            let receipt = DeliveryReceipt {
                message_id: sent.len().to_string(),
                sent_at: Utc::now(),
            };
            if let Some(nonce) = msg.delivery_nonce {
                delivery.posted.insert(nonce, receipt.clone());
            }
            (receipt, lost_reply)
        };
        if lost_reply {
            return std::future::pending().await;
        }
        Ok(receipt)
    }
    async fn edit(
        &self,
        target: &ChatTarget,
        receipt: &DeliveryReceipt,
        msg: OutboundMessage,
    ) -> ImResult<()> {
        let mut delivery = self.0.delivery.lock().unwrap();
        delivery
            .attempts
            .push(format!("edit:{}", receipt.message_id));
        if let Some(status) = delivery.failures.pop_front() {
            return Err(ImError::HttpStatus(status));
        }
        self.0.messages.lock().unwrap()[receipt.message_id.parse::<usize>().unwrap() - 1] =
            (target.clone(), msg.text);
        Ok(())
    }
}

#[async_trait]
impl CallAccess for Fake {
    fn capabilities(&self) -> CallCapabilities {
        self.caps
    }
    async fn find_current(&self, target: &ChatTarget, sender: &str) -> ImResult<Option<CallRef>> {
        assert_eq!(sender, "owner");
        Ok(Some(CallRef {
            target: target.clone(),
            requester: sender.into(),
            call_id: "room".into(),
            via: JoinVia::Channel,
        }))
    }
    async fn join(&self, _: &CallRef, speak: bool, _: CancellationToken) -> ImResult<Connection> {
        self.joins.fetch_add(1, Ordering::SeqCst);
        let events = self.events.lock().unwrap().take().unwrap();
        Ok(Connection {
            events,
            control: Box::new(Handle(
                self.announced.clone(),
                self.started.clone(),
                self.left.clone(),
            )),
            speaker: speak.then(|| Arc::new(Loudspeaker(self.played.clone())) as Arc<dyn CallSpeaker>),
        })
    }
}

struct Handle(Arc<AtomicBool>, Arc<Notify>, Arc<AtomicBool>);
#[async_trait]
impl CallControl for Handle {
    fn begin(&self) {
        assert!(self.0.load(Ordering::SeqCst));
        self.1.notify_one();
    }
    async fn leave(&self) {
        self.2.store(true, Ordering::SeqCst);
    }
}

/// Stands for any platform that takes PCM.
struct Loudspeaker(Arc<SyncMutex<Vec<Vec<i16>>>>);
#[async_trait]
impl CallSpeaker for Loudspeaker {
    async fn play(
        &self,
        mut audio: mpsc::Receiver<Vec<i16>>,
        cancel: CancellationToken,
    ) -> ImResult<Played> {
        self.0.lock().unwrap().push(vec![]);
        let mut played = Played::default();
        while let Some(frame) = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            frame = audio.recv() => frame,
        } {
            assert_eq!(frame.len(), VOICE_FRAME);
            self.0.lock().unwrap().last_mut().unwrap().extend(frame);
            played.speech_ms += 20;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(played)
    }
}

/// One second per clause.
#[derive(Clone, Default)]
struct Synthesizer(Arc<SyncMutex<Vec<(String, String)>>>, bool);
#[async_trait]
impl VoiceEngine for Synthesizer {
    async fn open(&self, _: &str, _: f32) -> Result<Arc<dyn Voice>, &'static str> {
        if self.1 {
            return Err("not installed");
        }
        Ok(Arc::new(self.clone()))
    }
}
#[async_trait]
impl Voice for Synthesizer {
    async fn speak(
        &self,
        text: &str,
        language: &str,
        output: &mpsc::Sender<Vec<i16>>,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        self.0.lock().unwrap().push((language.into(), text.into()));
        for _ in 0..50 {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = output.send(vec![1000; VOICE_FRAME]) => (),
            }
        }
        Ok(())
    }
}

enum Fault {
    Open,
    Push,
    Poll,
    Finish,
    Slow(u64),
}

struct Recognizer {
    start: u64,
    fault: Option<Fault>,
    cancelled: Arc<AtomicUsize>,
}
#[async_trait::async_trait]
impl Transcriber for Fake {
    async fn prepare(&self, wanted: Recognition) -> Result<Option<&'static str>, &'static str> {
        Ok((wanted == Recognition::DeepSeek).then_some("DeepSeek"))
    }
    fn open(&self, _: &Speaker) -> ImResult<Box<dyn Transcription>> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        let fault = self.faults.lock().unwrap().pop_front();
        if matches!(fault, Some(Fault::Open)) {
            return Err(ImError::Unsupported);
        }
        Ok(Box::new(Recognizer {
            start: 0,
            fault,
            cancelled: self.cancelled.clone(),
        }))
    }
}
fn segment(phase: Phase, at: u64, text: &str) -> Segment {
    Segment {
        id: "item".into(),
        start_ms: at,
        end_ms: at + 20,
        phase,
        text: text.into(),
    }
}
#[async_trait]
impl Transcription for Recognizer {
    fn push(&mut self, at: u64, pcm: &[i16]) -> ImResult<Vec<Segment>> {
        assert_eq!(pcm.len(), 320);
        assert!((pcm[200] - 1000).abs() < 3);
        if matches!(self.fault, Some(Fault::Push)) {
            return Err(ImError::Transport("queue full".into()));
        }
        self.start = at;
        Ok(vec![segment(Phase::Partial, at, "临时")])
    }
    fn poll(&mut self) -> ImResult<Vec<Segment>> {
        if matches!(self.fault, Some(Fault::Poll)) {
            return Err(ImError::Unsupported);
        }
        Ok(vec![])
    }
    async fn finish(&mut self) -> ImResult<Vec<Segment>> {
        match self.fault {
            Some(Fault::Finish) => return Err(ImError::Unsupported),
            Some(Fault::Slow(seconds)) => tokio::time::sleep(Duration::from_secs(seconds)).await,
            _ => (),
        }
        Ok(vec![
            segment(Phase::Final, self.start, "完成"),
            segment(Phase::SpeechEnd, self.start, ""),
        ])
    }
    fn cancel(&mut self) {
        self.cancelled.fetch_add(1, Ordering::SeqCst);
    }
}

fn user(id: &str) -> Participant {
    Participant {
        id: id.into(),
        sender_id: None,
        name: Some(format!("Speaker {id}")),
        bot: false,
    }
}
fn audio(track: u32) -> Event {
    Event::Audio {
        track,
        participant: None,
        rate_hz: 48000,
        channels: 2,
        pcm: [500, 1500].repeat(960),
    }
}
fn event(seq: u64, kind: Event) -> CallEvent {
    CallEvent {
        call_id: "room".into(),
        generation: 1,
        sequence: seq,
        at_ms: 0,
        kind,
    }
}
fn message(id: &str, text: &str) -> InboundMessage {
    InboundMessage {
        message_id: id.into(),
        target: ChatTarget {
            channel_id: "fake".into(),
            account_id: "account".into(),
            chat_id: "parent".into(),
            thread_id: Some("thread".into()),
        },
        sender_id: "owner".into(),
        sender_name: None,
        text: text.into(),
        attachments: vec![],
        quote_message_id: None,
        quote_text: None,
        timestamp: Utc::now(),
        is_group: true,
        mentioned_bot: true,
    }
}

struct Setup {
    hub: Arc<ImHub>,
    fake: Arc<Fake>,
    agent: Arc<Capture>,
    dir: tempfile::TempDir,
    tx: mpsc::Sender<CallEvent>,
}
impl Setup {
    async fn new(speakers: Speakers, text: bool, fail: bool, limits: CallLimits) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        state
            .update(|s| {
                s.settings
                    .allowed_senders
                    .insert("fake".into(), vec!["owner".into()]);
                s.settings.call_limits = limits;
            })
            .await
            .unwrap();
        let agent = Arc::new(Capture(
            Default::default(),
            Default::default(),
            Some(dir.path().join("calls")),
            Default::default(),
        ));
        let hub = ImHub::new(agent.clone(), state, dir.path().into());
        let (tx, rx) = mpsc::channel(64);
        let fake = Arc::new(Fake {
            caps: CallCapabilities {
                can_join: true,
                join_via: &[JoinVia::Channel],
                speakers,
                audio: !text,
                transcript: text,
                can_speak: true,
            },
            fail,
            events: SyncMutex::new(Some(rx)),
            messages: Default::default(),
            announced: Default::default(),
            started: Default::default(),
            left: Default::default(),
            joins: Default::default(),
            opened: Default::default(),
            faults: Default::default(),
            cancelled: Default::default(),
            delivery: Default::default(),
            text_only: Default::default(),
            played: Default::default(),
        });
        hub.register_channel(Arc::new(Channel(fake.clone()))).await;
        hub.set_call_transcriber(fake.clone());
        Self {
            hub,
            agent,
            dir,
            fake,
            tx,
        }
    }
    async fn begin(&self) -> tokio::task::JoinHandle<()> {
        let hub = self.hub.clone();
        let task = tokio::spawn(async move {
            hub.handle_event(InboundEvent::Message(message("1", "join")))
                .await;
        });
        self.fake.started.notified().await;
        task
    }
    fn send(&self, seq: u64, kind: Event) {
        self.tx.try_send(event(seq, kind)).unwrap();
    }
    fn line(&self, seq: u64, phase: Phase, text: &str) {
        let mut segment = segment(phase, seq * 20, text);
        segment.id = seq.to_string();
        self.send(
            seq,
            Event::Transcript {
                participant: None,
                segment,
            },
        );
    }
    fn folder(&self) -> PathBuf {
        fs::read_dir(self.dir.path().join("calls"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
    }
    fn log(&self) -> String {
        fs::read_to_string(self.folder().join("transcript.jsonl")).unwrap()
    }
    fn closed(&self) {
        assert!(self.fake.left.load(Ordering::SeqCst));
        assert!(self.tx.is_closed());
    }
}

async fn advance(seconds: u64) {
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::task::yield_now().await;
}

#[tokio::test(start_paused = true)]
async fn retries_final_posts_and_edits_without_duplicating_uncertain_delivery() {
    let s = Setup::new(Speakers::Unknown, true, false, Default::default()).await;
    let task = s.begin().await;
    s.fake
        .delivery
        .lock()
        .unwrap()
        .failures
        .extend([503, 429, 0]);
    s.line(1, Phase::Final, "first");
    for seconds in [2, 2, 2, 10, 2] {
        advance(seconds).await;
    }
    s.line(2, Phase::Partial, "draft");
    advance(2).await;
    s.fake.delivery.lock().unwrap().failures.push_back(502);
    s.line(3, Phase::Final, "second");
    advance(2).await;
    advance(2).await;
    s.send(4, Event::Ended(EndReason::Empty));
    task.await.unwrap();
    s.closed();
    let delivery = s.fake.delivery.lock().unwrap();
    let attempts = &delivery.attempts;
    assert_eq!(attempts.len(), 7, "{attempts:?}");
    assert!(attempts[..4].iter().all(|n| n == &attempts[0]));
    assert_ne!(attempts[4], attempts[0]);
    assert!(attempts[5].starts_with("edit:") && attempts[5] == attempts[6]);
    let sent = s.fake.messages.lock().unwrap();
    for text in ["first", "second"] {
        assert_eq!(sent.iter().filter(|(_, m)| m.contains(text)).count(), 1);
        assert_eq!(s.log().matches(text).count(), 1);
    }
    assert!(!sent.iter().any(|(_, m)| m.contains("draft")));
}

#[tokio::test(start_paused = true)]
async fn stalled_thread_drops_only_display_and_stops_after_sixty_seconds() {
    let s = Setup::new(Speakers::Unknown, true, false, Default::default()).await;
    let task = s.begin().await;
    s.fake.delivery.lock().unwrap().failures.extend([503; 50]);
    s.line(1, Phase::Final, "row");
    advance(2).await;
    assert_eq!(s.fake.delivery.lock().unwrap().attempts.len(), 1);
    for seq in 2..=350 {
        s.line(seq, Phase::Final, "row");
        if seq % 32 == 0 {
            tokio::task::yield_now().await;
        }
    }
    advance(59).await;
    assert_eq!(s.log().matches("row").count(), 350);
    assert!(!s.fake.left.load(Ordering::SeqCst));
    advance(1).await;
    assert!(s.fake.left.load(Ordering::SeqCst));
    task.await.unwrap();
    s.closed();
    assert!(s.log().contains("文字线程不可用"));
}

#[tokio::test(start_paused = true)]
async fn permanent_thread_errors_leave_without_retrying() {
    for status in [401, 403, 404] {
        let s = Setup::new(Speakers::Unknown, true, false, Default::default()).await;
        let task = s.begin().await;
        s.fake.delivery.lock().unwrap().failures.push_back(status);
        s.line(1, Phase::Final, "kept");
        advance(2).await;
        assert!(s.fake.left.load(Ordering::SeqCst));
        task.await.unwrap();
        assert_eq!(s.fake.delivery.lock().unwrap().attempts.len(), 1);
        assert!(s.log().contains("kept"));
    }
}

#[tokio::test(start_paused = true)]
async fn stop_channel_leaves_and_seals_wav_before_slow_final_or_timeout() {
    for delay in [20, 80] {
        let s = Setup::new(Speakers::Unknown, false, false, Default::default()).await;
        s.fake.faults.lock().unwrap().push_back(Fault::Slow(delay));
        let task = s.begin().await;
        s.send(1, audio(1));
        tokio::task::yield_now().await;
        let hub = s.hub.clone();
        let stop = tokio::spawn(async move { hub.stop_channel("fake").await });
        advance(1).await;
        assert!(s.fake.left.load(Ordering::SeqCst));
        assert!(s.tx.is_closed());
        let wav = hound::WavReader::open(s.folder().join("track-1.wav")).unwrap();
        assert_eq!(wav.duration(), 320);
        advance(11).await;
        assert!(!stop.is_finished() && !task.is_finished());
        let start = tokio::time::Instant::now();
        stop.await.unwrap();
        assert!(start.elapsed() <= Duration::from_secs(20));
        assert!(s.log().contains("停止请求"));
        task.await.unwrap();
        s.closed();
        assert_eq!(s.log().contains("完成"), delay < 30);
        assert_eq!(s.log().contains("transcription_gap"), delay > 30);
        assert_eq!(
            s.fake.cancelled.load(Ordering::SeqCst),
            usize::from(delay > 30)
        );
        assert!(!s.log().contains("转写收尾失败"));
    }
}

#[tokio::test(start_paused = true)]
async fn recognition_failures_mark_timed_gaps_and_reopen_without_losing_audio() {
    let s = Setup::new(Speakers::Unknown, false, false, Default::default()).await;
    s.fake
        .faults
        .lock()
        .unwrap()
        .extend([Fault::Open, Fault::Push, Fault::Poll, Fault::Finish]);
    let task = s.begin().await;
    for seq in 1..=3 {
        s.send(seq, audio(1));
    }
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    s.send(4, audio(1));
    s.send(5, Event::Silence { track: 1 });
    s.send(6, audio(1));
    s.send(7, Event::Ended(EndReason::Empty));
    task.await.unwrap();
    s.closed();
    let log = s.log();
    let mut gaps = log
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["transcription_gap"] == true && v["track"] == "mixed")
        .map(|v| {
            (
                v["start_ms"].as_u64().unwrap(),
                v["end_ms"].as_u64().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    gaps.sort_unstable();
    assert_eq!(gaps, [(0, 20), (20, 40), (40, 60), (60, 80)]);
    assert_eq!(s.fake.cancelled.load(Ordering::SeqCst), 3);
    assert_eq!(s.fake.opened.load(Ordering::SeqCst), 5);
    assert!(log.contains("完成") && log.contains("已无真人"));
    assert_eq!(
        hound::WavReader::open(s.folder().join("track-1.wav"))
            .unwrap()
            .duration(),
        5 * 320
    );
    assert_eq!(
        s.fake
            .messages
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, m)| t.thread_id.is_some() && m.contains("转写缺口"))
            .count(),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn failed_recognizer_does_not_reset_wav_filter_or_other_speaker() {
    let s = Setup::new(Speakers::Separate, false, false, Default::default()).await;
    s.fake.faults.lock().unwrap().push_back(Fault::Push);
    let task = s.begin().await;
    s.send(1, Event::Participants(vec![user("a"), user("b")]));
    for (track, id) in [(1, "a"), (2, "b")] {
        s.send(
            track as u64 + 1,
            Event::Bind {
                track,
                participant: id.into(),
            },
        );
    }
    for seq in 4..=9 {
        s.send(seq, audio(1 + (seq % 2) as u32));
    }
    s.send(10, Event::Ended(EndReason::Empty));
    task.await.unwrap();
    s.closed();
    let log = s.log();
    assert_eq!(log.matches("transcription_gap").count(), 1);
    assert_eq!(log.matches("完成").count(), 2);
    assert_eq!(s.fake.opened.load(Ordering::SeqCst), 3);
    let wav = |i| fs::read(s.folder().join(format!("track-{i}.wav"))).unwrap();
    assert_eq!(wav(1), wav(2));
}

#[tokio::test(start_paused = true)]
async fn separate_tracks_reconnect_loss_silence_and_empty_room() {
    let s = Setup::new(Speakers::Separate, false, false, Default::default()).await;
    let task = s.begin().await;
    s.send(1, Event::Participants(vec![user("a")]));
    s.send(
        2,
        Event::Bind {
            track: 1,
            participant: "a".into(),
        },
    );
    s.send(3, audio(1));
    s.send(3, audio(1));
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    assert!(s
        .fake
        .messages
        .lock()
        .unwrap()
        .iter()
        .any(|(_, m)| m.contains("临时")));
    s.send(4, Event::Gap { track: 1 });
    s.send(5, Event::Reconnecting);
    for (seq, kind) in [
        (1, Event::Connected),
        (2, Event::Joined(user("b"))),
        (
            3,
            Event::Bind {
                track: 1,
                participant: "b".into(),
            },
        ),
    ] {
        s.tx.try_send(CallEvent {
            generation: 2,
            ..event(seq, kind)
        })
        .unwrap();
    }
    s.send(9, Event::Left("b".into()));
    s.tx.try_send(CallEvent {
        generation: 2,
        ..event(4, audio(1))
    })
    .unwrap();
    s.tx.try_send(CallEvent {
        generation: 2,
        ..event(5, Event::Left("a".into()))
    })
    .unwrap();
    s.tx.try_send(CallEvent {
        generation: 2,
        ..event(6, Event::Left("b".into()))
    })
    .unwrap();
    task.await.unwrap();
    s.closed();
    let log = s.log();
    for id in ["a", "b"] {
        assert!(log.contains(&format!("Speaker {id}")));
    }
    assert_eq!(log.matches("完成").count(), 2);
    assert!(log.contains("已无真人") && log.contains("lost_track"));
    assert!(!log.contains("临时"));
    for i in 1..=2 {
        let file = s.folder().join(format!("track-{i}.wav"));
        let wav = fs::read(&file).unwrap();
        assert_eq!(&wav[24..28], &16000u32.to_le_bytes());
        assert_eq!(&wav[40..44], &640u32.to_le_bytes());
        assert_eq!(wav.len(), 684);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for (p, mode) in [
                (file, 0o600),
                (s.folder(), 0o700),
                (s.folder().join("transcript.jsonl"), 0o600),
            ] {
                assert_eq!(p.metadata().unwrap().permissions().mode() & 0o777, mode);
            }
        }
    }
    let messages = s.fake.messages.lock().unwrap();
    assert!(messages
        .iter()
        .any(|(t, m)| t.thread_id.is_some() && m.contains("Speaker b：完成")));
    assert!(!messages.iter().any(|(_, m)| m.contains("临时")));
}

#[cfg(feature = "local-asr")]
#[tokio::test]
async fn missing_model_never_joins_or_downloads() {
    let s = Setup::new(Speakers::Separate, false, false, Default::default()).await;
    let dir = s.dir.path().join("weights");
    s.hub
        .set_call_transcriber(Arc::new(LocalTranscriber::new(dir.clone(), None)));
    s.hub
        .clone()
        .handle_event(InboundEvent::Message(message("1", "join")))
        .await;
    assert!(!dir.exists() && !s.dir.path().join("calls").exists());
    assert_eq!(s.fake.joins.load(Ordering::SeqCst), 0);
    assert!(s
        .fake
        .messages
        .lock()
        .unwrap()
        .iter()
        .any(|(_, m)| m.contains("dcl voice-config local")));
}

#[cfg(feature = "local-asr")]
#[tokio::test]
#[ignore = "requires read-only ASR_FIXTURES from docs/local-asr.md"]
async fn tinyasr_simultaneous_tracks_match_saved_words_and_call_times() {
    let root = PathBuf::from(std::env::var_os("ASR_FIXTURES").unwrap());
    let s = Setup::new(Speakers::Separate, false, false, Default::default()).await;
    s.hub
        .set_call_transcriber(Arc::new(LocalTranscriber::new(root.join("weights"), None)));
    let task = tokio::time::timeout(Duration::from_secs(30), s.begin())
        .await
        .unwrap();
    let samples = ["zh00", "en00"].map(|name| {
        let mut wav = hound::WavReader::open(root.join(format!("samples/{name}.wav"))).unwrap();
        assert_eq!((wav.spec().sample_rate, wav.spec().channels), (16000, 1));
        wav.samples::<i16>().map(Result::unwrap).collect::<Vec<_>>()
    });
    s.send(1, Event::Participants(vec![user("zh"), user("en")]));
    let mut seq = 1;
    // Start the English speaker 400 ms later, while Chinese speech is in progress.
    for tick in 0..samples
        .iter()
        .map(|v| v.len().div_ceil(1600))
        .max()
        .unwrap()
        + 4
    {
        for (i, id) in ["zh", "en"].iter().enumerate() {
            let Some(index) = tick.checked_sub(i * 4) else {
                continue;
            };
            let Some(pcm) = samples[i].chunks(1600).nth(index) else {
                continue;
            };
            seq += 1;
            s.tx.send(CallEvent {
                at_ms: 500 + tick as u64 * 100,
                ..event(
                    seq,
                    Event::Audio {
                        track: i as u32,
                        participant: Some(id.to_string()),
                        rate_hz: 16000,
                        channels: 1,
                        pcm: pcm.to_vec(),
                    },
                )
            })
            .await
            .unwrap();
        }
    }
    s.tx.send(event(seq + 1, Event::Ended(EndReason::Empty)))
        .await
        .unwrap();
    task.await.unwrap();
    s.closed();
    let log = s.log();
    let lines: Vec<serde_json::Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        log.contains("已无真人") && !log.contains("Partial"),
        "{log}"
    );
    let messages = s.fake.messages.lock().unwrap();
    for (i, (id, word, other)) in [("zh", "瑜伽", "traffic"), ("en", "traffic", "瑜伽")]
        .into_iter()
        .enumerate()
    {
        let start = 500 + 400 * i as u64;
        let end = start + samples[i].len() as u64 / 16;
        let file = lines.iter().find(|l| l["participant"] == id).unwrap();
        assert_eq!(file["start_ms"], start);
        let wav = hound::WavReader::open(s.folder().join(file["track"].as_str().unwrap())).unwrap();
        assert_eq!(wav.duration() as usize, samples[i].len());
        let mut found = 0;
        for line in lines.iter().filter(|l| l["track"] == id) {
            let segment = &line["segment"];
            let text = segment["text"].as_str().unwrap();
            let from = segment["start_ms"].as_u64().unwrap();
            let until = segment["end_ms"].as_u64().unwrap();
            println!("{id} {from}..{until} ms {text}");
            assert!(start <= from && from < until && until <= end + 1);
            assert_eq!(line["speaker"], format!("Speaker {id}"));
            assert_eq!(segment["phase"], "Final");
            assert!(!text.contains(other));
            found += text.matches(word).count();
            assert!(messages.iter().any(
                |(t, m)| t.thread_id.is_some() && m.contains(&format!("Speaker {id}：{text}"))
            ));
        }
        assert!(found > 0, "{log}");
    }
}

#[tokio::test(start_paused = true)]
async fn mixed_audio_with_and_without_labels() {
    for labels in [true, false] {
        let s = Setup::new(Speakers::Labels, false, false, Default::default()).await;
        let task = s.begin().await;
        s.send(1, Event::Participants(vec![user("a"), user("b")]));
        s.send(2, audio(1));
        if labels {
            s.send(
                3,
                Event::SpeakerSpan {
                    start_ms: 0,
                    end_ms: 20,
                    participant: "a".into(),
                },
            );
        }
        s.send(4, Event::Ended(EndReason::Disconnected));
        task.await.unwrap();
        s.closed();
        assert!(s.log().contains(if labels {
            "Speaker a"
        } else {
            "未知或多人"
        }));
        assert_eq!(fs::read_dir(s.folder()).unwrap().count(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn native_text_deduplicates_and_quotes_each_line_once_in_its_thread() {
    let s = Setup::new(Speakers::Unknown, true, false, Default::default()).await;
    let task = s.begin().await;
    s.send(1, Event::Joined(user("a")));
    for seq in 2..5 {
        s.send(
            seq,
            Event::Transcript {
                participant: Some("a".into()),
                segment: segment(Phase::Final, 10, "今天"),
            },
        );
    }
    tokio::task::yield_now().await;
    let mut other = message("2", "别处");
    other.target.thread_id = Some("elsewhere".into());
    s.hub
        .clone()
        .handle_event(InboundEvent::Message(other))
        .await;
    s.hub
        .clone()
        .handle_event(InboundEvent::Message(message("3", "刚才说了什么？")))
        .await;
    let inputs = s.agent.0.lock().await;
    assert!(inputs[0].quote_text.is_none());
    assert_eq!(
        inputs[1]
            .quote_text
            .as_ref()
            .unwrap()
            .matches("今天")
            .count(),
        1
    );
    drop(inputs);
    s.send(
        5,
        Event::Transcript {
            participant: Some("a".into()),
            segment: Segment {
                id: "late".into(),
                ..segment(Phase::Final, 20, "明天")
            },
        },
    );
    tokio::task::yield_now().await;
    s.hub
        .clone()
        .handle_event(InboundEvent::Message(message("4", "leave")))
        .await;
    task.await.unwrap();
    s.closed();
    // What was said after the last question is still there after the call,
    // next to the message the user replied to, and only once.
    for (id, quote) in [("5", Some("引用")), ("6", None)] {
        let mut msg = message(id, "总结");
        msg.quote_text = quote.map(Into::into);
        s.hub.clone().handle_event(InboundEvent::Message(msg)).await;
    }
    let inputs = s.agent.0.lock().await;
    let quoted = inputs[2].quote_text.as_ref().unwrap();
    assert!(quoted.contains("引用") && quoted.contains("明天") && !quoted.contains("今天"));
    assert!(inputs[3].quote_text.is_none());
    drop(inputs);
    assert_eq!(s.fake.opened.load(Ordering::SeqCst), 0);
    assert_eq!(fs::read_dir(s.folder()).unwrap().count(), 1);
    assert_eq!(s.log().matches("今天").count(), 1);
}

#[tokio::test(start_paused = true)]
async fn text_only_channel_routes_private_join_and_leave_to_the_model() {
    let s = Setup::new(Speakers::Unknown, false, false, Default::default()).await;
    s.fake.text_only.store(true, Ordering::SeqCst);
    s.hub
        .state()
        .update(|state| state.settings.group_require_mention = false)
        .await
        .unwrap();
    for (id, command, is_group, mentioned) in [
        ("1", "join", false, false),
        ("2", "leave", false, false),
        ("3", "leave", true, false),
        ("4", "join", true, true),
    ] {
        let mut msg = message(id, command);
        msg.is_group = is_group;
        msg.mentioned_bot = mentioned;
        msg.target.thread_id = None;
        s.hub.clone().handle_event(InboundEvent::Message(msg)).await;
    }
    let prompts = s.agent.0.lock().await;
    assert_eq!(
        prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
        ["join", "leave", "leave"]
    );
    assert_eq!(
        s.fake
            .messages
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, m)| m.contains("不支持加入通话"))
            .count(),
        1
    );
    assert_eq!(s.fake.joins.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn denied_sender_missing_mention_dm_no_thread_and_failed_announcement_never_record() {
    let s = Setup::new(Speakers::Separate, false, true, Default::default()).await;
    for i in 0..5 {
        let mut msg = message(&i.to_string(), "join");
        match i {
            0 => msg.sender_id = "stranger".into(),
            1 => msg.mentioned_bot = false,
            2 => msg.is_group = false,
            3 => msg.target.thread_id = None,
            _ => {
                s.hub
                    .state()
                    .update(|v| v.settings.allowed_senders.clear())
                    .await
                    .unwrap();
            }
        }
        s.hub.clone().handle_event(InboundEvent::Message(msg)).await;
    }
    assert_eq!(s.fake.joins.load(Ordering::SeqCst), 0);
    s.hub
        .state()
        .update(|v| {
            v.settings
                .allowed_senders
                .insert("fake".into(), vec!["owner".into()])
        })
        .await
        .unwrap();
    s.hub
        .clone()
        .handle_event(InboundEvent::Message(message("5", "join")))
        .await;
    assert_eq!(s.fake.joins.load(Ordering::SeqCst), 1);
    assert!(!s.dir.path().join("calls").exists());
    s.closed();
}

#[tokio::test(start_paused = true)]
async fn early_packet_drop_silence_and_clock_jitter() {
    let s = Setup::new(Speakers::Unknown, false, false, Default::default()).await;
    let task = s.begin().await;
    s.send(1, Event::VoiceActivity);
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::task::yield_now().await;
    s.send(2, audio(1));
    s.send(3, Event::Silence { track: 1 });
    s.tx.try_send(CallEvent {
        at_ms: 19,
        ..event(4, audio(1))
    })
    .unwrap();
    s.send(5, Event::Ended(EndReason::Empty));
    task.await.unwrap();
    s.closed();
    assert_eq!(s.log().matches("完成").count(), 2);
    assert!(s
        .fake
        .messages
        .lock()
        .unwrap()
        .iter()
        .any(|(_, m)| m.contains("还没有听到声音")));
}

#[tokio::test(start_paused = true)]
async fn sparse_packets_warn_only_when_no_frames_decode() {
    let s = Setup::new(Speakers::Unknown, false, false, Default::default()).await;
    let task = s.begin().await;
    // Packets around the end of speech bring no sound. A second of them does.
    for (seq, packets, decoded, warnings) in
        [(1, 2, 1, 0), (2, 2, 0, 0), (3, 2, 1, 0), (4, 49, 0, 0), (5, 1, 0, 1)]
    {
        s.send(2 * seq, Event::VoiceActivity);
        s.send(2 * seq + 1, Event::Reception { packets, decoded });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(40)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            s.fake
                .messages
                .lock()
                .unwrap()
                .iter()
                .filter(|(t, m)| t.thread_id.is_none()
                    && (m.contains("无法解码") || m.contains("还没有听到")))
                .count(),
            warnings,
            "{seq}"
        );
    }
    s.send(99, Event::Ended(EndReason::Empty));
    task.await.unwrap();
    s.closed();
}

#[tokio::test(start_paused = true)]
async fn time_disk_cancel_reconnect_and_decode_diagnostic() {
    for scenario in ["time", "disk", "cancel", "offline"] {
        let limits = CallLimits {
            seconds: if scenario == "time" { 2 } else { 60 },
            bytes: 1024,
        };
        let s = Setup::new(Speakers::Unknown, false, false, limits).await;
        let task = s.begin().await;
        s.send(
            1,
            Event::Reception {
                packets: 70,
                decoded: 0,
            },
        );
        s.send(
            2,
            Event::Reception {
                packets: 70,
                decoded: 0,
            },
        );
        tokio::task::yield_now().await;
        match scenario {
            "disk" => {
                s.send(3, audio(0));
                s.send(4, audio(0));
            }
            "cancel" => s.hub.stop_channel("fake").await,
            "offline" => s.send(3, Event::Reconnecting),
            _ => (),
        }
        task.await.unwrap();
        s.closed();
        let log = s.log();
        assert!(
            log.contains(match scenario {
                "disk" => "磁盘上限",
                "time" => "时长上限",
                "cancel" => "停止请求",
                _ => "重连超时",
            }),
            "{log}"
        );
        let bytes: u64 = fs::read_dir(s.folder())
            .unwrap()
            .map(|f| f.unwrap().metadata().unwrap().len())
            .sum();
        assert!(bytes <= 1024);
        assert_eq!(
            s.fake
                .messages
                .lock()
                .unwrap()
                .iter()
                .filter(|(t, m)| t.thread_id.is_none() && m.contains("无法解码"))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn joining_from_a_channel_opens_a_thread_with_the_same_session() {
    let mut join = message("2", "join");
    join.target.thread_id = None;

    let s = Setup::new(Speakers::Unknown, true, false, Default::default()).await;
    s.hub
        .state()
        .set_binding(crate::state::SessionBinding {
            conversation_key: join.target.conversation_key(),
            session_id: "chosen".into(),
            workspace_path: None,
            updated_at: Utc::now(),
        })
        .await
        .unwrap();
    let (hub, sent) = (s.hub.clone(), join.clone());
    let task = tokio::spawn(async move { hub.handle_event(InboundEvent::Message(sent)).await });
    s.fake.started.notified().await;
    let thread = message("", "").target;
    let bound = s.hub.state().get_binding(&thread.conversation_key()).await.unwrap();
    assert_eq!(bound.session_id, "chosen");
    assert!(s.fake.messages.lock().unwrap().iter().any(|(t, m)| *t == thread && m.starts_with("准备加入通话")));
    s.hub.clone().handle_event(InboundEvent::Message(message("3", "leave"))).await;
    task.await.unwrap();
    s.closed();

    // Without the permission the person is told what to do, and nothing is joined.
    let s = Setup::new(Speakers::Unknown, true, true, Default::default()).await;
    s.hub.clone().handle_event(InboundEvent::Message(join.clone())).await;
    assert_eq!(s.fake.joins.load(Ordering::SeqCst), 0);
    let messages = s.fake.messages.lock().unwrap();
    assert!(matches!(&messages[..], [(t, m)] if *t == join.target && m.contains("创建线程")), "{messages:?}");
}

fn member(id: &str, sender: Option<&str>, bot: bool) -> Participant {
    Participant {
        sender_id: sender.map(str::to_owned),
        bot,
        ..user(id)
    }
}

impl Setup {
    async fn talking() -> (Self, Synthesizer, tokio::task::JoinHandle<()>) {
        let s = Self::new(Speakers::Separate, true, false, Default::default()).await;
        let voice = Synthesizer::default();
        s.hub.set_call_voice(Arc::new(voice.clone()));
        let task = s.begin().await;
        s.send(
            1,
            Event::Participants(vec![
                member("81", Some("owner"), false),
                member("82", Some("guest"), false),
                member("83", Some("owner"), true),
                member("84", None, false),
            ]),
        );
        (s, voice, task)
    }
    /// Each sentence lasts one second and starts at `at` seconds.
    fn say(&self, seq: u64, who: Option<&str>, at: u64, text: &str) {
        self.send(
            seq,
            Event::Transcript {
                participant: who.map(str::to_owned),
                segment: Segment {
                    id: seq.to_string(),
                    start_ms: at * 1000,
                    end_ms: at * 1000 + 1000,
                    phase: Phase::Final,
                    text: text.into(),
                },
            },
        );
    }
    async fn asked(&self) -> Vec<String> {
        let requests = self.agent.3.lock().await;
        let last = |r: &CallRequest| r.history.last().unwrap().text.clone();
        requests.iter().map(last).collect()
    }
}

#[tokio::test(start_paused = true)]
async fn only_a_direct_question_from_an_allowed_speaker_is_answered_aloud() {
    let (s, voice, task) = Setup::talking().await;
    let question = "Hey assistant, what does the blue table cost?";
    s.say(2, Some("81"), 1, "What does the blue table cost?");
    s.say(3, Some("82"), 2, question); // not allowed
    s.say(4, Some("83"), 3, question); // a bot, even with an allowed account
    s.say(5, Some("84"), 4, question); // no verified account
    s.say(6, None, 5, question); // unknown speaker
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(s.asked().await.is_empty());
    assert!(s.fake.played.lock().unwrap().is_empty());

    s.say(7, Some("81"), 10, question);
    tokio::time::sleep(Duration::from_secs(1)).await;
    // Transcription goes on while the answer is played.
    s.say(8, Some("82"), 11, "Somebody talks over the answer.");
    tokio::time::sleep(Duration::from_secs(5)).await;
    let asked = s.asked().await;
    assert_eq!(asked.len(), 1);
    assert!(asked[0].ends_with("Speaker 81 asks you aloud: what does the blue table cost?"));
    assert!(asked[0].contains("Speaker 82: Hey assistant"));
    assert_eq!(
        *voice.0.lock().unwrap(),
        [("en".into(), "Answer 1.".into()), ("en".into(), "It is forty dollars.".into())]
    );
    assert_eq!(s.fake.played.lock().unwrap()[0].len(), (100 + SIGN_FRAMES) * VOICE_FRAME);

    // Permission is checked for every question.
    s.hub
        .state()
        .update(|s| s.settings.allowed_senders.clear())
        .await
        .unwrap();
    s.say(9, Some("81"), 20, question);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(s.asked().await.len(), 1);

    s.send(10, Event::Ended(EndReason::Empty));
    task.await.unwrap();
    s.closed();
    let log = s.log();
    assert!(log.contains("Somebody talks over the answer."));
    assert!(log.contains(r#""question":"what does the blue table cost?""#));
    assert!(log.contains(r#""speech_ms":2000"#), "{log}");
    assert!(log.contains("Answer 1. It is forty dollars."));
    // The bot's own voice is a track of its own: 2 s at 16 kHz.
    let wav = fs::metadata(s.folder().join("track-1.wav")).unwrap().len();
    assert!((63_900..=64_044).contains(&wav), "{wav}");
    let messages = s.fake.messages.lock().unwrap();
    assert!(messages.iter().any(|(_, m)| m.contains("AI 助手：Answer 1.")));
    assert!(messages.iter().any(|(_, m)| m.starts_with("正在") && m.contains("助手，")));
}

#[tokio::test(start_paused = true)]
async fn a_question_may_follow_its_name_and_can_be_stopped() {
    let (s, _, task) = Setup::talking().await;
    s.say(2, Some("81"), 1, "Hey assistant.");
    s.say(3, Some("82"), 2, "What about me?");
    s.say(4, Some("81"), 4, "What does it cost?");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(s.asked().await.len(), 1);
    assert!(s.asked().await[0].ends_with("What does it cost?"));
    s.say(5, Some("82"), 5, "Stop."); // not allowed to
    tokio::time::sleep(Duration::from_millis(300)).await;
    let playing = s.fake.played.lock().unwrap()[0].len();
    s.say(6, Some("81"), 6, "Assistant, stop.");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let stopped = s.fake.played.lock().unwrap()[0].len();
    assert!(playing > 0 && stopped < playing + 5 * VOICE_FRAME, "{playing} {stopped}");
    assert_eq!(s.asked().await.len(), 1);

    // A newer question replaces the one that is being answered.
    s.say(7, Some("81"), 10, "Assistant, is it blue?");
    tokio::time::sleep(Duration::from_millis(500)).await;
    s.say(8, Some("81"), 12, "Assistant, or is it green?");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(s.asked().await.len(), 3);
    assert_eq!(s.fake.played.lock().unwrap()[2].len(), (100 + SIGN_FRAMES) * VOICE_FRAME);

    // Leaving ends an answer at once.
    s.say(9, Some("81"), 20, "Assistant, one more?");
    tokio::time::sleep(Duration::from_millis(500)).await;
    s.hub
        .clone()
        .handle_event(InboundEvent::Message(message("2", "leave")))
        .await;
    task.await.unwrap();
    s.closed();
    assert!(s.fake.played.lock().unwrap()[3].len() < 50 * VOICE_FRAME);
    assert_eq!(s.log().matches("（被打断）").count(), 3);
}

#[tokio::test(start_paused = true)]
async fn start_chat_answers_everything_its_sender_says_until_stop_chat() {
    let (s, _, task) = Setup::talking().await;
    let send = |id: &'static str, text: &'static str| {
        s.hub
            .clone()
            .handle_event(InboundEvent::Message(message(id, text)))
    };
    s.say(2, Some("81"), 1, "What does it cost?");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(s.asked().await.is_empty());

    send("2", "start_chat").await;
    s.say(3, Some("81"), 10, "What does it cost?");
    tokio::time::sleep(Duration::from_secs(5)).await;
    s.say(4, Some("81"), 20, "Um."); // not a word
    s.say(5, Some("82"), 21, "What does it cost?"); // somebody else
    s.say(6, None, 22, "What does it cost?"); // unknown speaker
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(s.asked().await.len(), 1);

    send("3", "stop_chat").await;
    s.say(7, Some("81"), 30, "What does it cost?");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(s.asked().await.len(), 1);

    send("4", "leave").await;
    task.await.unwrap();
    s.closed();
    send("5", "stop_chat").await;
    let messages = s.fake.messages.lock().unwrap();
    for text in ["发送 start_chat 的人", "聊天已关闭", "没有进行中的通话"] {
        assert!(messages.iter().any(|(_, m)| m.contains(text)), "{text}");
    }
}

#[tokio::test(start_paused = true)]
async fn talking_over_an_answer_ends_it_and_it_never_starts_over_the_asker() {
    let (s, _, task) = Setup::talking().await;
    s.hub
        .clone()
        .handle_event(InboundEvent::Message(message("2", "start_chat")))
        .await;
    let begins = |seq: u64, who: &str, turn: u64, phase: Phase| {
        s.send(
            seq,
            Event::Transcript {
                participant: Some(who.into()),
                segment: Segment {
                    id: turn.to_string(),
                    ..segment(phase, 1000, "")
                },
            },
        );
    };
    let length = |n: usize| s.fake.played.lock().unwrap()[n].len();
    s.say(2, Some("81"), 1, "What does it cost?");
    tokio::time::sleep(Duration::from_millis(500)).await;
    begins(3, "82", 3, Phase::Speaking); // somebody else
    tokio::time::sleep(Duration::from_millis(300)).await;
    let playing = length(0);
    begins(4, "81", 5, Phase::Speaking);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(playing > 30 * VOICE_FRAME, "{playing}");
    assert!(length(0) < playing + 5 * VOICE_FRAME, "{playing} {}", length(0));

    // What was said meanwhile is the next question, and a late "stop" is not.
    s.say(5, Some("81"), 4, "And the red one?");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(s.asked().await.len(), 2);
    assert_eq!(length(1), (100 + SIGN_FRAMES) * VOICE_FRAME);
    s.say(6, Some("81"), 12, "Stop.");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(s.asked().await.len(), 2);

    // The asker goes on before the answer: nothing is said until they are done,
    // and then all of it is answered.
    begins(7, "81", 9, Phase::Speaking);
    s.say(8, Some("81"), 20, "What about delivery");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(s.asked().await.len(), 2);
    s.say(9, Some("81"), 24, "to the next town?");
    tokio::time::sleep(Duration::from_secs(5)).await;
    let asked = s.asked().await;
    assert_eq!(asked.len(), 3);
    assert!(asked[2].ends_with("What about delivery to the next town?"), "{}", asked[2]);

    // A cough after a question only delays the answer.
    begins(10, "81", 11, Phase::Speaking);
    s.say(11 + 1, Some("81"), 30, "Is it blue?");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(s.asked().await.len(), 3);
    begins(13, "81", 11, Phase::SpeechEnd);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(s.asked().await.len(), 4);
    s.send(14, Event::Ended(EndReason::Empty));
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_word_that_arrives_as_silence_is_asked_for_once() {
    let s = Setup::new(Speakers::Separate, false, false, Default::default()).await;
    let voice = Synthesizer::default();
    s.hub.set_call_voice(Arc::new(voice.clone()));
    let task = s.begin().await;
    s.send(
        1,
        Event::Participants(vec![
            member("81", Some("owner"), false),
            member("82", Some("guest"), false),
        ]),
    );
    s.hub
        .clone()
        .handle_event(InboundEvent::Message(message("2", "start_chat")))
        .await;
    let mut seq = 1;
    let mut open = |track: u32, who: &str, at_ms: u64, ms: usize| {
        for kind in [
            Event::Bind { track, participant: who.into() },
            Event::Audio {
                track,
                participant: None,
                rate_hz: 48_000,
                channels: 1,
                pcm: vec![0; 48 * ms],
            },
            Event::Silence { track },
        ] {
            seq += 1;
            s.tx.try_send(CallEvent { at_ms, ..event(seq, kind) }).unwrap();
        }
    };
    let said = || voice.0.lock().unwrap().len();
    open(1, "81", 1_000, 200); // a click of the microphone
    open(2, "82", 2_000, 960); // does not chat
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(said(), 0);
    open(1, "81", 6_000, 960);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(said(), 1);
    open(1, "81", 12_000, 960);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(said(), 1);
    assert!(s.asked().await.is_empty());
    s.send(900, Event::Ended(EndReason::Empty));
    task.await.unwrap();
    let messages = s.fake.messages.lock().unwrap();
    assert_eq!(messages.iter().filter(|(_, m)| m.contains("Krisp")).count(), 1);
}

#[tokio::test(start_paused = true)]
async fn start_chat_without_a_call_joins_one() {
    let s = Setup::new(Speakers::Separate, true, false, Default::default()).await;
    s.hub.set_call_voice(Arc::new(Synthesizer::default()));
    let hub = s.hub.clone();
    let task = tokio::spawn(async move {
        hub.handle_event(InboundEvent::Message(message("1", "start_chat")))
            .await;
    });
    s.fake.started.notified().await;
    s.send(1, Event::Participants(vec![member("81", Some("owner"), false)]));
    s.say(2, Some("81"), 1, "What does it cost?");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(s.asked().await.len(), 1);
    s.send(3, Event::Ended(EndReason::Empty));
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn people_are_told_when_their_speech_leaves_the_computer() {
    for online in [true, false] {
        let s = Setup::new(Speakers::Separate, false, false, Default::default()).await;
        if online {
            s.hub
                .state()
                .update(|s| s.settings.call_voice.recognition = Recognition::DeepSeek)
                .await
                .unwrap();
        }
        let task = s.begin().await;
        s.send(1, Event::Ended(EndReason::Empty));
        task.await.unwrap();
        let messages = s.fake.messages.lock().unwrap();
        let told = messages.iter().any(|(_, m)| m.contains("DeepSeek"));
        assert_eq!(told, online);
    }
}

#[tokio::test(start_paused = true)]
async fn calls_without_local_speech_or_with_it_switched_off_only_listen() {
    for off in [true, false] {
        let s = Setup::new(Speakers::Separate, true, false, Default::default()).await;
        s.hub
            .state()
            .update(|s| s.settings.call_voice.enabled = !off)
            .await
            .unwrap();
        s.hub
            .set_call_voice(Arc::new(Synthesizer(Default::default(), !off)));
        let task = s.begin().await;
        s.send(1, Event::Participants(vec![member("81", Some("owner"), false)]));
        s.say(2, Some("81"), 1, "Hey assistant, can you hear me?");
        tokio::time::sleep(Duration::from_secs(3)).await;
        s.send(3, Event::Ended(EndReason::Empty));
        task.await.unwrap();
        assert!(s.asked().await.is_empty());
        assert!(s.log().contains("can you hear me?"));
        let messages = s.fake.messages.lock().unwrap();
        assert!(!messages.iter().any(|(_, m)| m.contains("出声问 AI")));
        assert_eq!(messages.iter().any(|(_, m)| m.contains("not installed")), !off);
    }
}
