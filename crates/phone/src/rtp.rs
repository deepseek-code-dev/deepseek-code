use crate::{Frame, Media, SAMPLES};
use anyhow::{ensure, Context, Result};
use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Law {
    Mu,
    A,
}

impl Law {
    fn payload(self) -> u8 {
        if self == Self::Mu {
            0
        } else {
            8
        }
    }

    fn encode(self, sample: i16) -> u8 {
        let positive = sample >= 0;
        let mag = i32::from(sample).unsigned_abs();
        let (x, mask) = match self {
            Self::Mu => (mag.min(32635) + 132, if positive { 0xff } else { 0x7f }),
            Self::A => (
                mag - u32::from(!positive),
                if positive { 0xd5 } else { 0x55 },
            ),
        };
        let exp = 24u32.saturating_sub(x.leading_zeros());
        let shift = if self == Self::Mu {
            exp + 3
        } else {
            (exp + 3).max(4)
        };
        mask ^ ((exp << 4) | ((x >> shift) & 15)) as u8
    }

    fn decode(self, byte: u8) -> i16 {
        let b = byte ^ if self == Self::Mu { 0xff } else { 0x55 };
        let exp = (b >> 4) & 7;
        let n = i16::from(b & 15);
        let value = match self {
            Self::Mu => ((n * 8 + 132) << exp) - 132,
            Self::A if exp == 0 => n * 16 + 8,
            Self::A => (n * 16 + 264) << (exp - 1),
        };
        if (b & 128 == 0) == (self == Self::Mu) {
            value
        } else {
            -value
        }
    }
}

pub(crate) struct Format {
    law: Law,
    event: Option<u8>,
    addr: SocketAddr,
}

impl Format {
    pub fn parse(sdp: &str, server: Ipv4Addr) -> Result<Self> {
        let mut ip = None;
        let mut port = None;
        let mut types = Vec::new();
        let mut event = None;
        for line in sdp.lines() {
            if let Some(media) = line.strip_prefix("m=") {
                ensure!(port.is_none(), "multiple media streams");
                let mut parts = media.split_ascii_whitespace();
                ensure!(parts.next() == Some("audio"), "expected audio");
                port = parts
                    .next()
                    .and_then(|p| p.parse::<u16>().ok())
                    .filter(|p| *p >= 1024);
                ensure!(
                    port.is_some() && parts.next() == Some("RTP/AVP"),
                    "unsupported RTP"
                );
                types = parts.filter_map(|p| p.parse::<u8>().ok()).collect();
            } else if let Some(c) = line.strip_prefix("c=IN IP4 ") {
                ip = Some(c.trim().parse::<Ipv4Addr>()?);
            } else if let Some(map) = line.strip_prefix("a=rtpmap:") {
                if let Some((id, encoding)) = map.split_once(' ') {
                    if encoding.eq_ignore_ascii_case("telephone-event/8000") {
                        event = id.parse().ok();
                    }
                }
            }
        }
        let ip = ip.context("missing SDP address")?;
        // Do not let a caller redirect RTP to LAN services or third parties.
        ensure!(ip == server, "SIP provider must anchor RTP");
        let law = types
            .iter()
            .find_map(|n| match n {
                0 => Some(Law::Mu),
                8 => Some(Law::A),
                _ => None,
            })
            .context("no G.711 codec")?;
        Ok(Self {
            law,
            event: event.filter(|id| (96..=127).contains(id) && types.contains(id)),
            addr: (ip, port.context("missing audio")?).into(),
        })
    }

    pub fn sdp(local: SocketAddr, answer: Option<&Self>) -> String {
        let ip = local.ip();
        let port = local.port();
        let id = rand::random::<u32>();
        let (mut types, mut map) = match answer.map(|f| f.law) {
            None => (
                "0 8".to_owned(),
                "a=rtpmap:0 PCMU/8000\r\na=rtpmap:8 PCMA/8000\r\n".to_owned(),
            ),
            Some(law) => {
                let pt = law.payload();
                let codec = if pt == 0 { "PCMU" } else { "PCMA" };
                (pt.to_string(), format!("a=rtpmap:{pt} {codec}/8000\r\n"))
            }
        };
        if let Some(pt) = answer.map_or(Some(101), |f| f.event) {
            types.push_str(&format!(" {pt}"));
            map.push_str(&format!(
                "a=rtpmap:{pt} telephone-event/8000\r\na=fmtp:{pt} 0-15\r\n"
            ));
        }
        format!("v=0\r\no=- {id} {id} IN IP4 {ip}\r\ns=Call\r\nc=IN IP4 {ip}\r\nt=0 0\r\nm=audio {port} RTP/AVP {types}\r\n{map}a=ptime:20\r\na=sendrecv\r\n")
    }
}

#[derive(Default)]
struct Jitter {
    next: Option<u32>,
    pending: HashMap<u32, i16>,
}

impl Jitter {
    fn put(&mut self, law: Law, stamp: u32, audio: &[u8]) {
        let delta = self.next.map(|n| stamp.wrapping_sub(n) as i32);
        if delta.is_none_or(|d| d.unsigned_abs() > 8000) {
            self.pending.clear();
            self.next = Some(stamp.wrapping_sub(320));
        }
        if let Some(next) = self.next {
            for (i, &sample) in audio.iter().enumerate() {
                let t = stamp.wrapping_add(i as u32);
                if t.wrapping_sub(next) < 2400 {
                    self.pending.insert(t, law.decode(sample));
                }
            }
        }
    }

    fn take(&mut self) -> Frame {
        let Some(t) = self.next else {
            return [0; SAMPLES];
        };
        self.next = Some(t.wrapping_add(SAMPLES as u32));
        std::array::from_fn(|i| self.pending.remove(&t.wrapping_add(i as u32)).unwrap_or(0))
    }
}

pub(crate) struct Rtp {
    socket: UdpSocket,
    format: Format,
    seq: u16,
    stamp: u32,
    ssrc: u32,
    remote: Option<u32>,
    event: Option<u32>,
    jitter: Jitter,
}

impl Rtp {
    pub fn new(socket: UdpSocket, format: Format) -> Self {
        Self {
            socket,
            format,
            seq: rand::random(),
            stamp: rand::random(),
            ssrc: rand::random(),
            remote: None,
            event: None,
            jitter: Jitter::default(),
        }
    }

    fn receive(&mut self, addr: SocketAddr, p: &[u8]) -> Option<char> {
        if addr.ip() != self.format.addr.ip()
            || addr.port() < 1024
            || p.len() < 12
            || p[0] >> 6 != 2
        {
            return None;
        }
        let mut pos = 12 + 4 * usize::from(p[0] & 15);
        if p[0] & 16 != 0 {
            let len = u16::from_be_bytes(p.get(pos + 2..pos + 4)?.try_into().ok()?);
            pos += 4 + 4 * usize::from(len);
        }
        let end = if p[0] & 32 == 0 {
            p.len()
        } else {
            p.len().checked_sub(usize::from(*p.last()?))?
        };
        let data = p.get(pos..end)?;
        let stamp = u32::from_be_bytes(p[4..8].try_into().ok()?);
        let ssrc = u32::from_be_bytes(p[8..12].try_into().ok()?);
        let pt = p[1] & 127;
        if self
            .remote
            .is_some_and(|id| ssrc != id || addr != self.format.addr)
        {
            return None;
        }
        if pt == self.format.law.payload() && (1..=960).contains(&data.len()) {
            self.remote = Some(ssrc);
            self.format.addr = addr;
            self.jitter.put(self.format.law, stamp, data);
        } else if Some(pt) == self.format.event
            && data.len() >= 4
            && data[1] & 128 != 0
            && self.event != Some(stamp)
        {
            self.event = Some(stamp);
            return b"0123456789*#ABCD"
                .get(usize::from(data[0]))
                .copied()
                .map(char::from);
        }
        None
    }
}

impl Media for Rtp {
    fn exchange(&mut self, output: &Frame) -> io::Result<(Frame, Option<char>)> {
        let mut buf = [0; 1501];
        let mut digit = None;
        for _ in 0..32 {
            match self.socket.recv_from(&mut buf) {
                Ok((n, addr)) if n <= 1500 => digit = self.receive(addr, &buf[..n]).or(digit),
                Ok(_) => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        buf[0] = 128;
        buf[1] = self.format.law.payload();
        buf[2..4].copy_from_slice(&self.seq.to_be_bytes());
        buf[4..8].copy_from_slice(&self.stamp.to_be_bytes());
        buf[8..12].copy_from_slice(&self.ssrc.to_be_bytes());
        for (sample, byte) in output.iter().zip(&mut buf[12..]) {
            *byte = self.format.law.encode(*sample);
        }
        self.socket
            .send_to(&buf[..12 + SAMPLES], self.format.addr)?;
        self.seq = self.seq.wrapping_add(1);
        self.stamp = self.stamp.wrapping_add(SAMPLES as u32);
        Ok((self.jitter.take(), digit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn g711_and_jitter_wrap() {
        assert_eq!(Law::Mu.encode(0), 255);
        assert_eq!(Law::A.encode(0), 213);
        for law in [Law::Mu, Law::A] {
            for sample in i16::MIN..=i16::MAX {
                assert!(sample.abs_diff(law.decode(law.encode(sample))) <= 644);
            }
        }
        let mut j = Jitter::default();
        j.put(Law::Mu, 0, &[0; 160]);
        j.put(Law::Mu, 0u32.wrapping_sub(160), &[128; 160]);
        assert_eq!(j.take(), [0; 160]);
        assert_eq!(j.take(), [32124; 160]);
        assert_eq!(j.take(), [-32124; 160]);
        assert_eq!(j.take(), [0; 160]);
    }
}
