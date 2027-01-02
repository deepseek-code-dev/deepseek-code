//! Phone lines are independent endpoints. A call owns a media connection and
//! a per-call context in a host session; no protocol credentials cross that boundary.
mod call;
mod chosen;
pub use chosen::Chosen;
pub mod daemon;
pub mod online;
mod pace;
mod reply;
mod rtp;
pub use rtp::Received;
mod save;
pub use call::Switch;
pub mod setup;
pub mod sip;
pub mod speech;

use anyhow::{ensure, Result};
use deepseek_code_im::calls::Recognition;
pub use deepseek_code_im::phone::number;
pub use ipnet::Ipv4Net as MediaNetwork;
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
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
    pub web_search: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    pub server: String,
    pub port: u16,
    pub protocol: Protocol,
    #[serde(default)]
    pub media_networks: Vec<MediaNetwork>,
    pub username: String,
    pub password: String,
    pub callers: Vec<String>,
    pub anyone: bool,
    pub outbound: bool,
    pub record: bool,
    pub language: String,
    /// Another voice than [`speech::PHONE_VOICE`].
    #[serde(default)]
    pub voice: Option<String>,
    #[serde(default)]
    pub recognition: Recognition,
    pub notice: String,
    pub max_seconds: u32,
    pub silence_seconds: u32,
}

pub fn validate_media_networks(networks: &[MediaNetwork]) -> Result<()> {
    ensure!(networks.len() <= 64, "at most 64 --media-network entries");
    for net in networks {
        let ip = net.addr();
        ensure!(
            net.prefix_len() >= 8 && ip == net.network(),
            "--media-network requires an IPv4 network address with prefix /8 through /32"
        );
        // A /8 or longer cannot cross a first-octet boundary. Check both
        // containment directions for the smaller link-local block, too.
        ensure!(
            !matches!(ip.octets()[0], 0 | 127 | 224..=255)
                && !ip.is_link_local()
                && !net.contains(&Ipv4Addr::new(169, 254, 0, 0)),
            "--media-network must not include unspecified, loopback, link-local, multicast, reserved or broadcast addresses"
        );
    }
    Ok(())
}

impl Line {
    pub fn validate(&self) -> Result<()> {
        number(&self.number)?;
        validate_media_networks(&self.media_networks)?;
        ensure!(
            !self.share_project || self.anyone || !self.callers.is_empty() || self.outbound,
            "project sharing requires inbound or outbound permission"
        );
        ensure!(
            !self.web_search || !self.anyone,
            "web search is not available to everyone who calls"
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
            self.voice
                .as_deref()
                .is_none_or(|v| online::all_voices().contains(&v)),
            "unknown voice"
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
    /// Statistics for the call record, if the transport keeps them.
    fn received(&self) -> Option<Received> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_networks_are_bounded_and_exclude_special_ranges() {
        for invalid in ["bad", "192.0.2.1", "192.0.2.0/33", "::1/128"] {
            assert!(invalid.parse::<MediaNetwork>().is_err(), "{invalid}");
        }
        for blocked in [
            "0.0.0.0/0",
            "10.0.0.0/7",
            "192.0.2.1/24",
            "0.0.0.0/32",
            "0.0.0.0/8",
            "127.0.0.0/8",
            "127.0.0.2/32",
            "169.254.1.1/32",
            "169.254.0.0/16",
            "169.0.0.0/8",
            "224.0.0.0/8",
            "239.255.255.255/32",
            "255.255.255.255/32",
        ] {
            assert!(
                validate_media_networks(&[blocked.parse().unwrap()]).is_err(),
                "{blocked}"
            );
        }
        for allowed in [
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.1.1/32",
            "169.255.0.0/16",
        ] {
            validate_media_networks(&[allowed.parse().unwrap()]).unwrap();
        }
        let network = "192.0.2.0/24".parse().unwrap();
        validate_media_networks(&[network; 64]).unwrap();
        assert!(validate_media_networks(&[network; 65]).is_err());
    }
}
