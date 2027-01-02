//! Speech services on the internet. What they are given leaves the computer.
use async_trait::async_trait;
use deepseek_code_foundation::speech_text::recites;
use futures::stream::BoxStream;
use tokio::time::Duration;

mod deepseek;
mod openai;

pub use deepseek::{DeepSeek, DEEPSEEK_VOICES};
pub use openai::{Models, OpenAi, OPENAI_VOICES};

/// The sample rate of the speech that a service makes.
pub const VOICE_HZ: u32 = 24_000;
const ASR_HZ: usize = 16_000;
/// The longest turn that is sent.
const MAX_TURN: usize = 110 * ASR_HZ;
/// Someone is waiting, and the local models can take over.
const WAIT: Duration = Duration::from_secs(5);

/// Asked for every request, so a new key needs no restart.
type Key = Box<dyn Fn() -> Option<String> + Send + Sync>;

/// Mono speech at [`VOICE_HZ`], as it is made. An error means that the
/// rest is missing.
pub type SpeechStream = BoxStream<'static, anyhow::Result<Vec<i16>>>;

/// What is known about a turn before it is recognized.
#[derive(Clone, Debug, Default)]
pub struct Hints {
    /// `en` or `zh`, if beyond doubt.
    pub language: Option<&'static str>,
    /// What was last said to this person, and where they are.
    pub context: String,
}

#[async_trait]
pub trait SpeechService: Send + Sync {
    /// The company that people are told their speech is sent to.
    fn name(&self) -> &'static str;
    fn voices(&self) -> &'static [&'static str];
    /// Whether a key is set up.
    fn ready(&self) -> bool;
    /// Whether recognition uses [`Hints::context`].
    fn reads_context(&self) -> bool {
        false
    }
    /// Connects ahead of the next request, which otherwise waits for that.
    async fn connect(&self);
    /// The words of one turn of mono 16 kHz speech.
    async fn recognize(&self, pcm: &[i16], hints: &Hints) -> anyhow::Result<String>;
    async fn speak(&self, text: &str, voice: &str) -> anyhow::Result<SpeechStream>;
}

/// The words of one turn, without the hints that a model repeats instead of
/// what it could not make out.
pub async fn recognize(
    service: &dyn SpeechService,
    pcm: &[i16],
    mut hints: Hints,
) -> anyhow::Result<String> {
    let text = service.recognize(pcm, &hints).await?;
    if !recites(&text, &hints.context) {
        return Ok(text);
    }
    hints.context.clear();
    service.recognize(pcm, &hints).await
}

fn wav(pcm: &[i16]) -> Vec<u8> {
    let bytes = pcm.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend((36 + bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1u16, 1].into_iter().flat_map(u16::to_le_bytes));
    out.extend(
        [ASR_HZ as u32, 2 * ASR_HZ as u32]
            .into_iter()
            .flat_map(u32::to_le_bytes),
    );
    out.extend([2u16, 16].into_iter().flat_map(u16::to_le_bytes));
    out.extend_from_slice(b"data");
    out.extend(bytes.to_le_bytes());
    out.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    out
}

/// Joins samples that are split between two parts.
#[derive(Default)]
struct Samples(Option<u8>);

impl Samples {
    pub fn push(&mut self, part: &[u8]) -> Vec<i16> {
        let mut pcm = Vec::with_capacity(part.len() / 2 + 1);
        for &byte in part {
            match self.0.take() {
                Some(low) => pcm.push(i16::from_le_bytes([low, byte])),
                None => self.0 = Some(byte),
            }
        }
        pcm
    }

    pub fn whole(&self) -> bool {
        self.0.is_none()
    }
}
