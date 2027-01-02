//! Media adapters terminate the platform protocol here. Only the session knows
//! about recording, time limits, recognition and posting to a text conversation.
mod audio;
mod command;
mod deepseek;
mod openai;
mod service;
pub use audio::Doubler;
pub(crate) use command::Command;
pub use deepseek::{DeepSeek, DEEPSEEK_VOICES};
pub use openai::{OpenAi, OPENAI_VOICES};
pub use service::{Hints, SpeechService, SpeechStream};
#[cfg(feature = "local-asr")]
mod local;
#[cfg(feature = "local-asr")]
pub use local::LocalTranscriber;
mod recording;
pub use recording::Recording;
pub mod reply;
mod session;
mod transcript;
mod voice;
pub use voice::{
    CallSpeaker, CallVoice, Played, Recognition, Voice, VoiceEngine, VOICE_FRAME, VOICE_HZ,
};

use crate::channel::ChatTarget;
use crate::ImResult;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub(crate) use session::Calls;
pub use session::CHANNEL_STOP_WAIT;

#[derive(Clone, Copy, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct CallLimits {
    pub seconds: u64,
    pub bytes: u64,
}

impl Default for CallLimits {
    fn default() -> Self {
        Self {
            seconds: 3600,
            bytes: 512 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinVia {
    Channel,
    MeetingNumber,
    Link,
    Invitation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speakers {
    Separate,
    Labels,
    Unknown,
}

#[derive(Clone, Copy, Debug)]
pub struct CallCapabilities {
    pub can_join: bool,
    pub join_via: &'static [JoinVia],
    pub speakers: Speakers,
    pub audio: bool,
    pub transcript: bool,
    pub can_speak: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct CallRef {
    pub target: ChatTarget,
    pub requester: String,
    pub call_id: String,
    pub via: JoinVia,
}

#[async_trait]
pub trait CallAccess: Send + Sync {
    fn capabilities(&self) -> CallCapabilities;
    async fn find_current(&self, source: &ChatTarget, sender: &str) -> ImResult<Option<CallRef>>;
    /// Revalidate the requester at join. Dropping an incomplete join must undo it.
    /// Join muted unless `speak`, which is only asked for with `can_speak`.
    async fn join(
        &self,
        call: &CallRef,
        speak: bool,
        cancel: CancellationToken,
    ) -> ImResult<Connection>;
}

pub struct Connection {
    pub events: mpsc::Receiver<CallEvent>,
    pub control: Box<dyn CallControl>,
    /// Present if the call was joined to speak.
    pub speaker: Option<Arc<dyn CallSpeaker>>,
}

#[async_trait]
pub trait CallControl: Send + Sync {
    /// Never queue pre-announcement audio or text. Start the media clock here.
    fn begin(&self);
    async fn leave(&self);
}

#[derive(Clone)]
pub struct Participant {
    pub id: String,
    pub sender_id: Option<String>,
    pub name: Option<String>,
    pub bot: bool,
}

/// The receiver is scoped to one connection instance. All times are ms from
/// begin(), including across reconnects. Sequence numbers increase per generation.
pub struct CallEvent {
    pub call_id: String,
    pub generation: u64,
    pub sequence: u64,
    pub at_ms: u64,
    pub kind: Event,
}

pub enum Event {
    Connected,
    Reconnecting,
    Participants(Vec<Participant>),
    Joined(Participant),
    Left(String),
    Bind {
        track: u32,
        participant: String,
    },
    Gap {
        track: u32,
    },
    /// A speaker was signalled, even if encrypted frames never reach the decoder.
    VoiceActivity,
    Silence {
        track: u32,
    },
    /// Incremental counts, not totals. Silence alone is not a decode failure.
    Reception {
        packets: u64,
        decoded: u64,
    },
    Audio {
        track: u32,
        participant: Option<String>,
        rate_hz: u32,
        channels: u16,
        pcm: Vec<i16>,
    },
    SpeakerSpan {
        start_ms: u64,
        end_ms: u64,
        participant: String,
    },
    Transcript {
        participant: Option<String>,
        segment: Segment,
    },
    Ended(EndReason),
}

#[derive(Clone, Copy, Debug)]
pub enum EndReason {
    Disconnected,
    Removed,
    Empty,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Phase {
    /// The person has begun to talk. There are no words yet.
    Speaking,
    Partial,
    Final,
    SpeechEnd,
}

#[derive(Clone, Serialize)]
pub struct Segment {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub phase: Phase,
    pub text: String,
}

/// Implementations must not block the media loop; a
/// compute-heavy model should run on a worker with a bounded input queue.
#[async_trait]
pub trait Transcriber: Send + Sync {
    /// Check availability before joining. Only return a safe public hint.
    /// Names the online service that speech is sent to, which only `wanted`
    /// allows.
    async fn prepare(&self, _wanted: Recognition) -> Result<Option<&'static str>, &'static str> {
        Ok(None)
    }
    /// What the assistant just said aloud, which the next words may answer.
    fn said(&self, _text: &str) {}
    /// A person gets a new stream after every pause, with the same `speaker`.
    fn open(&self, speaker: &Speaker) -> ImResult<Box<dyn Transcription>>;
}

/// What a transcriber wants to remember about one person during a call.
#[derive(Clone, Default)]
pub struct Speaker(Arc<std::sync::OnceLock<Arc<dyn std::any::Any + Send + Sync>>>);

impl Speaker {
    /// The same value for every stream. Each transcriber uses one type.
    pub fn memory<T: Default + Send + Sync + 'static>(&self) -> Arc<T> {
        let memory = self.0.get_or_init(|| Arc::new(T::default()));
        memory.clone().downcast().unwrap_or_default()
    }
}

#[async_trait]
pub trait Transcription: Send {
    fn push(&mut self, at_ms: u64, mono_16khz: &[i16]) -> ImResult<Vec<Segment>>;
    fn poll(&mut self) -> ImResult<Vec<Segment>> {
        Ok(vec![])
    }
    async fn finish(&mut self) -> ImResult<Vec<Segment>>;
    fn cancel(&mut self);
}
