//! Own exactly one driver for the current voice server. Never forward voice
//! credentials, packets or audio to the text Gateway.
use super::{Lease, Snapshot};
use crate::calls::{
    CallEvent, CallSpeaker, Doubler, EndReason, Event, Participant, Played, VOICE_HZ,
};
use crate::{ImError, ImResult};
use async_trait::async_trait;
use songbird::input::core::io::MediaSource;
use songbird::input::{AudioStream, Input, LiveInput, RawAdapter};
use songbird::{driver::DecodeMode, Config, CoreEvent, Driver, EventContext, EventHandler};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Seek, SeekFrom};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{timeout, Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Opus takes 48 kHz. Doubling the speech here keeps Songbird from resampling.
const PLAY_HZ: u32 = 2 * VOICE_HZ;
/// Five milliseconds: one filler step, and the fade of a cancelled answer.
const STEP: usize = PLAY_HZ as usize / 200;

/// One answer as an endless-looking file. Songbird reads it on its audio
/// thread, so reading must never wait: what is missing becomes silence.
pub(super) struct Answer {
    audio: mpsc::Receiver<Vec<i16>>,
    cancel: CancellationToken,
    double: Doubler,
    bytes: VecDeque<u8>,
    last: f32,
    ending: bool,
    /// Silence was put in, so speech starts again from zero.
    resuming: bool,
    played: Played,
    done: Option<oneshot::Sender<Played>>,
}

impl Answer {
    fn new(
        first: Vec<i16>,
        audio: mpsc::Receiver<Vec<i16>>,
        cancel: CancellationToken,
    ) -> (Self, oneshot::Receiver<Played>) {
        let (done, finished) = oneshot::channel();
        let mut answer = Self {
            audio,
            cancel,
            double: Doubler::default(),
            bytes: VecDeque::new(),
            last: 0.0,
            ending: false,
            resuming: true,
            played: Played::default(),
            done: Some(done),
        };
        answer.speech(&first);
        (answer, finished)
    }

    fn write(&mut self, samples: impl IntoIterator<Item = f32>) {
        for s in samples {
            self.last = s;
            self.bytes.extend(s.to_le_bytes());
        }
    }

    fn speech(&mut self, pcm: &[i16]) {
        self.played.speech_ms += pcm.len() as u64 * 1000 / u64::from(VOICE_HZ);
        let pcm = self.double.push(pcm);
        let ramp = if std::mem::take(&mut self.resuming) {
            STEP
        } else {
            0
        };
        self.write(pcm.into_iter().enumerate().map(|(i, s)| {
            let gain = if i < ramp {
                i as f32 / ramp as f32
            } else {
                1.0
            };
            gain * f32::from(s) / 32768.0
        }));
    }

    /// Ends at zero: cutting a sound off in the middle would click.
    fn fade(&mut self) {
        let from = self.last;
        self.write((1..=STEP).map(|i| from * (1.0 - i as f32 / STEP as f32)));
        self.ending = true;
    }

    /// Only an answer that got to its end reports itself.
    fn fill(&mut self) -> bool {
        if self.ending {
            if let Some(done) = self.done.take() {
                let _ = done.send(self.played);
            }
            return false;
        }
        if self.cancel.is_cancelled() {
            self.fade();
            return true;
        }
        match self.audio.try_recv() {
            Ok(pcm) => self.speech(&pcm),
            Err(mpsc::error::TryRecvError::Empty) => {
                if self.last != 0.0 {
                    self.fade();
                    self.ending = false;
                } else {
                    self.write([0.0; STEP]);
                }
                self.resuming = true;
                self.played.gaps_ms += 5;
            }
            Err(mpsc::error::TryRecvError::Disconnected) => {
                let tail = self.double.push(&[0; Doubler::LATE]);
                self.write(tail.into_iter().map(|s| f32::from(s) / 32768.0));
                self.fade();
            }
        }
        true
    }
}

impl Read for Answer {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.bytes.is_empty() {
            if !self.fill() {
                return Ok(0);
            }
        }
        // A short read: the decoder must not take silence for speech that is
        // only a moment away.
        self.bytes.read(out)
    }
}

impl Seek for Answer {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

impl MediaSource for Answer {
    fn is_seekable(&self) -> bool {
        false
    }
    fn byte_len(&self) -> Option<u64> {
        None
    }
}

pub(super) struct Speaker {
    answers: mpsc::Sender<Answer>,
    state: watch::Receiver<Snapshot>,
}

impl Speaker {
    pub fn new(state: watch::Receiver<Snapshot>) -> (Self, mpsc::Receiver<Answer>) {
        let (answers, rx) = mpsc::channel(1);
        (Self { answers, state }, rx)
    }
}

#[async_trait]
impl CallSpeaker for Speaker {
    async fn play(
        &self,
        mut audio: mpsc::Receiver<Vec<i16>>,
        cancel: CancellationToken,
    ) -> ImResult<Played> {
        let silenced = || ImError::Transport("the bot may not speak in this channel".into());
        if self.state.borrow().silenced {
            return Err(silenced());
        }
        let first = tokio::select! {
            _ = cancel.cancelled() => None,
            first = audio.recv() => first,
        };
        let Some(first) = first else {
            return Ok(Played::default());
        };
        let (answer, mut finished) = Answer::new(first, audio, cancel.clone());
        let lost = |_| ImError::Transport("the voice connection was lost".into());
        self.answers.send(answer).await.map_err(|_| silenced())?;
        tokio::select! {
            played = &mut finished => played.map_err(lost),
            // Songbird stops reading while it reconnects.
            _ = cancel.cancelled() => Ok(timeout(Duration::from_millis(500), finished)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()),
        }
    }
}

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
                eprintln!(
                    "[IM Discord] voice connection ended: {:?} {:?}",
                    d.kind, d.reason
                );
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
    fn new(tx: mpsc::Sender<Signal>, speak: bool) -> Self {
        let config = Config::default().decode_mode(DecodeMode::Decode(Default::default()));
        let mut driver = Driver::new(config);
        driver.mute(!speak);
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

    fn play(&mut self, answer: Answer) {
        let input = AudioStream {
            input: Box::new(RawAdapter::new(answer, PLAY_HZ, 1)) as Box<dyn MediaSource>,
        };
        // The handle is not needed: the answer itself watches for a cancel.
        drop(
            self.0
                .play_only_input(Input::Live(LiveInput::Raw(input), None)),
        );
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
                        // Another bot's sound is not kept, but it was decoded.
                        decoded += u64::from(!lost && pcm.is_some_and(|v| !v.is_empty()));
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
    mut answers: Option<mpsc::Receiver<Answer>>,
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
        let mut receiver = Receiver::new(signals, answers.is_some());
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
                Some(answer) = async { answers.as_mut()?.recv().await }, if answers.is_some() => {
                    receiver.play(answer);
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

    fn samples(answer: &mut Answer, ms: usize) -> Vec<f32> {
        let mut bytes = vec![0; ms * 48 * 4];
        let mut at = 0;
        while at < bytes.len() {
            match answer.read(&mut bytes[at..]).unwrap() {
                0 => break,
                n => at += n,
            }
        }
        bytes[..at]
            .chunks(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect()
    }

    fn steepest(pcm: &[f32]) -> f32 {
        pcm.windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn late_speech_and_a_cancelled_answer_fade_instead_of_clicking() {
        let tone = |from: usize| -> Vec<i16> {
            (from..from + 480)
                .map(|i| (16_000.0 * (i as f32 * 0.05).sin()) as i16)
                .collect()
        };
        let (tx, rx) = mpsc::channel(8);
        let cancel = CancellationToken::new();
        let (mut answer, mut finished) = Answer::new(tone(0), rx, cancel.clone());
        tx.try_send(tone(480)).unwrap();
        let mut heard = samples(&mut answer, 40);
        assert!(heard.iter().any(|s| s.abs() > 0.45));
        heard.extend(samples(&mut answer, 20)); // nothing is ready
        assert!(heard[heard.len() - 480..].iter().all(|&s| s == 0.0));
        tx.try_send(tone(990)).unwrap();
        heard.extend(samples(&mut answer, 20));
        cancel.cancel();
        heard.extend(samples(&mut answer, 1000));
        assert!(steepest(&heard) < 0.05, "{}", steepest(&heard));
        assert_eq!(*heard.last().unwrap(), 0.0);
        let played = finished.try_recv().unwrap();
        assert_eq!((played.speech_ms, played.gaps_ms), (60, 20));

        // Without a cancel, the end of the speech ends the answer.
        let (tx, rx) = mpsc::channel(8);
        let (mut answer, mut finished) = Answer::new(tone(0), rx, CancellationToken::new());
        drop(tx);
        let heard = samples(&mut answer, 1000);
        assert!((960..1400).contains(&heard.len()), "{}", heard.len());
        assert_eq!(finished.try_recv().unwrap().gaps_ms, 0);
    }

    /// Songbird's own decoder must give back the speech, sample by sample.
    #[test]
    fn songbird_decodes_an_answer_unchanged() {
        use songbird::input::codecs::{get_codec_registry, get_probe};
        use songbird::input::core::{audio::SampleBuffer, errors::Error};
        let pcm: Vec<i16> = (0..24_000)
            .map(|i| (16_000.0 * (i as f32 * 0.05).sin()) as i16)
            .collect();
        let whole = || {
            let (tx, rx) = mpsc::channel(64);
            let mut frames = pcm.chunks(480).map(<[i16]>::to_vec);
            let first = frames.next().unwrap();
            frames.for_each(|f| tx.try_send(f).unwrap());
            Answer::new(first, rx, CancellationToken::new())
        };
        let expected = samples(&mut whole().0, 2000);
        let (answer, mut finished) = whole();
        let input = AudioStream {
            input: Box::new(RawAdapter::new(answer, PLAY_HZ, 1)) as Box<dyn MediaSource>,
        };
        let LiveInput::Parsed(mut parsed) = LiveInput::Raw(input)
            .promote(get_codec_registry(), get_probe())
            .unwrap()
        else {
            panic!("not parsed");
        };
        let mut heard = Vec::new();
        loop {
            match parsed.format.next_packet() {
                Ok(packet) => {
                    let audio = parsed.decoder.decode(&packet).unwrap();
                    assert_eq!(audio.spec().rate, 48_000);
                    let mut buf = SampleBuffer::<f32>::new(audio.capacity() as u64, *audio.spec());
                    buf.copy_interleaved_ref(audio);
                    heard.extend_from_slice(buf.samples());
                }
                Err(Error::IoError(_)) => break,
                Err(e) => panic!("{e}"),
            }
        }
        // At most one packet of the final silence may be missing.
        assert!(heard.len() + 960 >= expected.len() && heard.len() >= 48_000);
        let n = heard.len().min(expected.len());
        assert_eq!(heard[..n], expected[..n]);
        assert_eq!(finished.try_recv().unwrap().gaps_ms, 0);
    }

    #[tokio::test]
    async fn muted_driver_speaking_ssrc_reuse_loss_reconnect_and_diagnostics() {
        let (signals, mut input) = mpsc::channel(8);
        let driver = Receiver::new(signals.clone(), false);
        assert!(driver.0.is_mute());
        assert!(!Receiver::new(signals.clone(), true).0.is_mute());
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
