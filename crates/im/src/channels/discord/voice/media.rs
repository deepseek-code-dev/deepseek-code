//! Own exactly one receive-only driver for the current voice server. Never
//! forward voice credentials, packets or audio to the text Gateway.
use super::{Lease, Snapshot};
use crate::calls::{CallEvent, EndReason, Event, Participant};
use async_trait::async_trait;
use songbird::{driver::DecodeMode, Config, CoreEvent, Driver, EventContext, EventHandler};
use std::collections::{HashMap, HashSet};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

enum Signal {
    Connected,
    Reconnected,
    Failed,
    Speaking(u32, String, bool),
    Disconnected(String),
    Packet,
    Tick(Vec<Frame>, Vec<u32>),
}

struct Frame {
    ssrc: u32,
    lost: bool,
    pcm: Option<Vec<i16>>,
}

#[derive(Clone)]
struct Listener(mpsc::Sender<Signal>);

#[async_trait]
impl EventHandler for Listener {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<songbird::Event> {
        let event = match ctx {
            EventContext::DriverConnect(_) => Signal::Connected,
            EventContext::DriverReconnect(_) => Signal::Reconnected,
            EventContext::DriverDisconnect(d) => {
                eprintln!("[IM Discord] voice connection ended: {:?} {:?}", d.kind, d.reason);
                Signal::Failed
            }
            EventContext::ClientDisconnect(d) => Signal::Disconnected(d.user_id.to_string()),
            EventContext::SpeakingStateUpdate(s) => Signal::Speaking(
                s.ssrc,
                s.user_id?.to_string(),
                s.speaking.microphone() || s.speaking.priority(),
            ),
            EventContext::RtpPacket(_) => Signal::Packet,
            EventContext::VoiceTick(tick) => Signal::Tick(
                tick.speaking
                    .iter()
                    .map(|(&ssrc, data)| Frame {
                        ssrc,
                        lost: data.packet.is_none(),
                        pcm: data.decoded_voice.clone(),
                    })
                    .collect(),
                tick.silent.iter().copied().collect(),
            ),
            _ => return None,
        };
        let _ = self.0.send(event).await;
        None
    }
}

struct Receiver(Driver);

impl Receiver {
    fn new(tx: mpsc::Sender<Signal>) -> Self {
        let config = Config::default().decode_mode(DecodeMode::Decode(Default::default()));
        let mut driver = Driver::new(config);
        driver.mute(true);
        for event in [
            CoreEvent::DriverConnect,
            CoreEvent::DriverReconnect,
            CoreEvent::DriverDisconnect,
            CoreEvent::SpeakingStateUpdate,
            CoreEvent::ClientDisconnect,
            CoreEvent::VoiceTick,
            CoreEvent::RtpPacket,
        ] {
            driver.add_global_event(songbird::Event::Core(event), Listener(tx.clone()));
        }
        Self(driver)
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.0.leave();
    }
}

struct Stream {
    room: String,
    start: Instant,
    generation: u64,
    sequence: u64,
    tx: mpsc::Sender<CallEvent>,
    people: HashMap<String, Participant>,
    bindings: HashMap<u32, String>,
    active: HashSet<u32>,
    packets: u64,
}

impl Stream {
    fn new(room: String, tx: mpsc::Sender<CallEvent>) -> Self {
        Self {
            room,
            start: Instant::now(),
            generation: 0,
            sequence: 0,
            tx,
            people: HashMap::new(),
            bindings: HashMap::new(),
            active: HashSet::new(),
            packets: 0,
        }
    }

    fn emit(&mut self, kind: Event) -> Result<(), ()> {
        self.sequence += 1;
        self.tx
            .try_send(CallEvent {
                call_id: self.room.clone(),
                generation: self.generation,
                sequence: self.sequence,
                at_ms: self.start.elapsed().as_millis() as u64,
                kind,
            })
            .map_err(|_| ())
    }

    fn reset(&mut self) -> Result<(), ()> {
        self.generation += 1;
        self.sequence = 0;
        self.packets = 0;
        self.active.clear();
        self.bindings.clear();
        self.emit(Event::Reconnecting)
    }

    fn unbind(&mut self, user: &str) -> Result<(), ()> {
        let tracks: Vec<_> = self
            .bindings
            .iter()
            .filter_map(|(&t, p)| (p == user).then_some(t))
            .collect();
        for track in tracks {
            self.bindings.remove(&track);
            if self.active.remove(&track) {
                self.emit(Event::Silence { track })?;
            }
        }
        Ok(())
    }

    fn members(&mut self, next: &HashMap<String, Participant>) -> Result<(), ()> {
        // A watch snapshot can combine a join and a leave. Announce joiners
        // first so a hand-off doesn't look like a momentarily empty room.
        for (id, person) in next {
            if !self.people.contains_key(id) {
                self.emit(Event::Joined(person.clone()))?;
            }
        }
        for id in self.people.keys().cloned().collect::<Vec<_>>() {
            if !next.contains_key(&id) {
                self.unbind(&id)?;
                self.emit(Event::Left(id))?;
            }
        }
        self.people = next.clone();
        self.emit(Event::Participants(next.values().cloned().collect()))
    }

    fn handle(&mut self, signal: Signal) -> Result<(), ()> {
        match signal {
            Signal::Connected => {
                eprintln!("[IM Discord] voice connected");
                self.emit(Event::Connected)?
            }
            Signal::Reconnected => {
                self.reset()?;
                self.emit(Event::Connected)?;
            }
            Signal::Failed => {
                self.emit(Event::Ended(EndReason::Failed))?;
                return Err(());
            }
            Signal::Disconnected(user) => self.unbind(&user)?,
            Signal::Speaking(track, participant, speaking) => {
                if self.bindings.get(&track) != Some(&participant) {
                    if self.active.remove(&track) {
                        self.emit(Event::Silence { track })?;
                    }
                    self.unbind(&participant)?;
                    self.bindings.insert(track, participant.clone());
                    self.emit(Event::Bind { track, participant })?;
                }
                // Songbird may drop DAVE frames before even firing RtpPacket.
                if speaking {
                    self.emit(Event::VoiceActivity)?;
                }
            }
            Signal::Packet => self.packets += 1,
            Signal::Tick(frames, silent) => {
                let mut decoded = 0;
                for Frame {
                    ssrc: track,
                    lost,
                    pcm,
                } in frames
                {
                    let Some(user) = self.bindings.get(&track) else {
                        continue;
                    };
                    if !self.people.get(user).is_some_and(|p| !p.bot) {
                        continue;
                    }
                    if let Some(pcm) = pcm.filter(|v| !v.is_empty()) {
                        // Include Opus loss concealment, but don't count it as successful decryption.
                        decoded += u64::from(!lost);
                        self.active.insert(track);
                        self.emit(Event::Audio {
                            track,
                            participant: None,
                            rate_hz: 48_000,
                            channels: 2,
                            pcm,
                        })?;
                    } else if lost {
                        self.emit(Event::Gap { track })?;
                    }
                }
                for track in silent {
                    if self.active.remove(&track) {
                        self.emit(Event::Silence { track })?;
                    }
                }
                let packets = std::mem::take(&mut self.packets);
                if packets > 0 || decoded > 0 {
                    self.emit(Event::Reception { packets, decoded })?;
                }
            }
        }
        Ok(())
    }
}

pub(super) async fn run(
    lease: &Lease,
    room: String,
    mut updates: watch::Receiver<Snapshot>,
    tx: mpsc::Sender<CallEvent>,
) {
    let mut stream = Stream::new(room, tx);
    'server: loop {
        if updates.has_changed().is_err() || stream.reset().is_err() {
            return;
        }
        let state = updates.borrow_and_update().clone();
        if state.empty {
            let _ = stream.emit(Event::Ended(EndReason::Empty));
            return;
        }
        if state.removed {
            let _ = stream.emit(Event::Ended(EndReason::Removed));
            return;
        }
        let Ok(info) = state.info(lease, &stream.room) else {
            return;
        };
        let Some(info) = info.filter(|_| state.online) else {
            if updates.changed().await.is_err() {
                return;
            }
            continue;
        };
        if stream.members(&state.members).is_err() {
            return;
        }
        let (signals, mut rx) = mpsc::channel(256);
        let mut receiver = Receiver::new(signals);
        // Completion comes through DriverConnect/DriverDisconnect. Dropping the
        // result handle does not cancel the driver, dropping Receiver does.
        drop(receiver.0.connect(info));
        loop {
            tokio::select! {
                biased;
                update = updates.changed() => {
                    if update.is_err() { return; }
                    let now = updates.borrow_and_update();
                    if !now.online || now.empty || now.removed || now.session != state.session || now.server != state.server {
                        continue 'server;
                    }
                    if stream.members(&now.members).is_err() { return; }
                }
                signal = rx.recv() => {
                    let Some(signal) = signal else { return };
                    if stream.handle(signal).is_err() { return; }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Signal {
        Signal::Tick(
            vec![Frame {
                ssrc: 7,
                lost: false,
                pcm: Some(vec![1000; 1920]),
            }],
            vec![],
        )
    }

    #[tokio::test]
    async fn muted_driver_speaking_ssrc_reuse_loss_reconnect_and_diagnostics() {
        let (signals, mut input) = mpsc::channel(8);
        let driver = Receiver::new(signals.clone());
        assert!(driver.0.is_mute());
        let listener = Listener(signals);
        let (tx, mut events) = mpsc::channel(64);
        let mut stream = Stream::new("77".into(), tx);
        stream.reset().unwrap();
        let mut people = ["81", "82"]
            .map(|id| {
                (
                    id.to_string(),
                    Participant {
                        id: id.into(),
                        sender_id: Some(id.into()),
                        name: None,
                        bot: false,
                    },
                )
            })
            .into_iter()
            .collect::<HashMap<_, _>>();
        stream.members(&people).unwrap();
        stream.handle(Signal::Connected).unwrap();
        stream.handle(frame()).unwrap(); // unbound, must not guess
        let speaking = serde_json::from_value(
            serde_json::json!({"user_id":"81","ssrc":7,"speaking":1,"delay":0}),
        )
        .unwrap();
        listener
            .act(&EventContext::SpeakingStateUpdate(speaking))
            .await;
        stream.handle(input.recv().await.unwrap()).unwrap();
        for _ in 0..50 {
            stream.handle(Signal::Packet).unwrap();
        }
        stream.handle(Signal::Tick(vec![], vec![])).unwrap();
        stream.handle(frame()).unwrap();
        stream
            .handle(Signal::Tick(
                vec![Frame {
                    ssrc: 7,
                    lost: true,
                    pcm: None,
                }],
                vec![],
            ))
            .unwrap();
        stream.handle(Signal::Tick(vec![], vec![7])).unwrap();
        stream.handle(Signal::Reconnected).unwrap();
        stream.handle(frame()).unwrap(); // old generation
        stream
            .handle(Signal::Speaking(7, "82".into(), true))
            .unwrap();
        stream.handle(frame()).unwrap();
        people.remove("82");
        stream.members(&people).unwrap();
        stream.handle(frame()).unwrap(); // departed
        let mut audio = vec![];
        let mut binds = vec![];
        let (mut gap, mut silence, mut activity, mut undecoded) = (false, false, false, false);
        while let Ok(e) = events.try_recv() {
            match e.kind {
                Event::Bind {
                    track: 7,
                    participant,
                } => binds.push(participant),
                Event::Audio {
                    track: 7,
                    rate_hz: 48000,
                    channels: 2,
                    pcm,
                    ..
                } => {
                    assert_eq!(pcm.len(), 1920);
                    audio.push(e.generation);
                }
                Event::Gap { track: 7 } => gap = true,
                Event::Silence { track: 7 } => silence = true,
                Event::Reception {
                    packets: 50,
                    decoded: 0,
                } => undecoded = true,
                Event::VoiceActivity => activity = true,
                _ => (),
            }
        }
        assert_eq!(binds, ["81", "82"]);
        assert_eq!(audio, [1, 2]);
        assert!(gap && silence && activity && undecoded);
    }
}
