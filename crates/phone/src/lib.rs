//! Phone lines are independent endpoints. A call owns a media connection and
//! a fresh host session; no protocol credentials cross that boundary.
mod call;
pub mod daemon;
mod reply;
mod rtp;
mod save;
pub use call::Switch;
pub mod setup;
pub mod sip;
pub mod speech;

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Udp,
    Tcp,
    Tls,
}

impl Protocol {
    pub fn name(self) -> &'static str {
        match self {
            Self::Udp => "UDP",
            Self::Tcp => "TCP",
            Self::Tls => "TLS",
        }
    }
}

/// Kept in the IM account store. Never derive Debug: this includes credentials.
#[derive(Clone, Serialize, Deserialize)]
pub struct Line {
    pub number: String,
    pub project: PathBuf,
    #[serde(default)]
    pub brief: String,
    #[serde(default)]
    pub share_project: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    pub server: String,
    pub port: u16,
    pub protocol: Protocol,
    pub username: String,
    pub password: String,
    pub callers: Vec<String>,
    pub anyone: bool,
    pub outbound: bool,
    pub record: bool,
    pub language: String,
    pub notice: String,
    pub max_seconds: u32,
    pub silence_seconds: u32,
}

pub fn number(s: &str) -> Result<()> {
    let digits = s.strip_prefix('+').unwrap_or(s);
    ensure!(
        (1..=15).contains(&digits.len()) && digits.bytes().all(|c| c.is_ascii_digit()),
        "expected one phone number (digits with optional leading +)"
    );
    Ok(())
}

impl Line {
    pub fn validate(&self) -> Result<()> {
        number(&self.number)?;
        ensure!(
            !self.share_project || (!self.anyone && (!self.callers.is_empty() || self.outbound)),
            "project sharing requires allowed callers or outbound only; incompatible with --accept-anyone"
        );
        if let Some(model) = &self.model {
            ensure!(
                model.len() <= 512
                    && !model.chars().any(|c| c.is_control() || c.is_whitespace())
                    && model
                        .split_once("::")
                        .is_some_and(|(p, m)| !p.is_empty() && !m.is_empty() && !m.contains("::")),
                "expected --model PROVIDER::MODEL"
            );
        }
        for caller in &self.callers {
            number(caller)?;
        }
        let atom = |s: &str| {
            !s.is_empty()
                && s.len() <= 253
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        };
        ensure!(
            atom(&self.server) && self.port != 0,
            "invalid SIP host or port"
        );
        ensure!(
            atom(self.username.trim_start_matches('+'))
                && !self.username.starts_with("++")
                && !self.password.is_empty(),
            "invalid SIP account"
        );
        ensure!(
            matches!(self.language.as_str(), "zh" | "en")
                && self.brief.len() <= 8192
                && self.notice.len() <= 512
                && !self.notice.chars().any(char::is_control),
            "invalid speech settings"
        );
        ensure!(
            (1..=3600).contains(&self.max_seconds) && (1..=300).contains(&self.silence_seconds),
            "invalid call limits"
        );
        ensure!(
            self.project.is_absolute() && self.project.is_dir(),
            "missing project directory"
        );
        Ok(())
    }
}

pub const SAMPLES: usize = 160;
pub type Frame = [i16; SAMPLES];

/// One tick of the playout clock (20 ms mono at 8 kHz). No audio may be
/// queued by the transport: a cancelled turn stops at the very next tick.
pub trait Media: Send {
    fn exchange(&mut self, output: &Frame) -> std::io::Result<(Frame, Option<char>)>;
}
