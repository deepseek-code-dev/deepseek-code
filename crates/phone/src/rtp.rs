use crate::{Frame, Media, MediaNetwork, SAMPLES};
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
    pub fn parse(
        sdp: &str,
        server: Ipv4Addr,
        networks: &[MediaNetwork],
    ) -> Result<Self, &'static str> {
        let mut ip = None;
        let mut port = None;
        let mut types = Vec::new();
        let mut event = None;
        for line in sdp.lines() {
            if let Some(media) = line.strip_prefix("m=") {
                if port.is_some() {
                    return Err("multiple media streams");
                }
                let mut parts = media.split_ascii_whitespace();
                if parts.next() != Some("audio") {
                    return Err("expected audio");
                }
                port = parts
                    .next()
                    .and_then(|p| p.parse::<u16>().ok())
                    .filter(|p| *p >= 1024);
                if port.is_none() || parts.next() != Some("RTP/AVP") {
                    return Err("unsupported RTP");
                }
                types = parts.filter_map(|p| p.parse::<u8>().ok()).collect();
            } else if let Some(c) = line.strip_prefix("c=IN IP4 ") {
                ip = Some(
                    c.trim()
                        .parse::<Ipv4Addr>()
                        .map_err(|_| "invalid SDP address")?,
                );
            } else if let Some(map) = line.strip_prefix("a=rtpmap:") {
                if let Some((id, encoding)) = map.split_once(' ') {
                    if encoding.eq_ignore_ascii_case("telephone-event/8000") {
                        event = id.parse().ok();
                    }
                }
            }
        }
        let ip = ip.ok_or("missing SDP IPv4 address")?;
        // Networks authorize SDP destinations, not packet sources. Rtp::receive
        // still requires this exact IP, even before learning the symmetric port.
        if ip != server && !networks.iter().any(|net| net.contains(&ip)) {
            return Err("media address not allowed; see --media-network");
        }
        let law = types
            .iter()
            .find_map(|n| match n {
                0 => Some(Law::Mu),
                8 => Some(Law::A),
                _ => None,
            })
            .ok_or("no G.711 codec")?;
        Ok(Self {
            law,
            event: event.filter(|id| (96..=127).contains(id) && types.contains(id)),
            addr: (ip, port.ok_or("missing audio")?).into(),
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

/// Buffers received audio. The delay grows when packets start to arrive later,
/// so late speech is heard instead of dropped, and shrinks again in pauses.
#[derive(Default)]
struct Jitter {
    next: Option<u32>,
    /// End of the newest audio received.
    end: u32,
    pending: HashMap<u32, i16>,
    /// Smallest amount of audio left after playout, and frames since it reset.
    spare: i32,
    frames: u32,
    /// Times the delay had to grow.
    late: u32,
}

impl Jitter {
    fn put(&mut self, law: Law, stamp: u32, audio: &[u8]) {
        let gap = self.next.map(|n| stamp.wrapping_sub(n) as i32);
        let newest = self.next.is_none() || stamp.wrapping_sub(self.end) as i32 >= 0;
        match gap {
            Some(gap) if gap.unsigned_abs() <= 8000 => {
                // A reordered old packet is useless, but when the newest audio
                // is late, all that follows will be late as well.
                if gap < 0 && newest {
                    self.next = Some(stamp.wrapping_sub(SAMPLES as u32));
                    self.late += 1;
                    self.measure();
                }
            }
            _ => {
                self.pending.clear();
                self.next = Some(stamp.wrapping_sub(320));
                self.end = stamp;
                self.measure();
            }
        }
        if let Some(next) = self.next {
            for (i, &sample) in audio.iter().enumerate() {
                let t = stamp.wrapping_add(i as u32);
                if t.wrapping_sub(next) < 9600 {
                    self.pending.insert(t, law.decode(sample));
                }
            }
            let end = stamp.wrapping_add(audio.len() as u32);
            if end.wrapping_sub(self.end) as i32 > 0 {
                self.end = end;
            }
        }
    }

    fn measure(&mut self) {
        self.spare = i32::MAX;
        self.frames = 0;
    }

    fn take(&mut self) -> Frame {
        let frame = self.pop();
        let Some(next) = self.next else {
            return frame;
        };
        self.spare = self.spare.min(self.end.wrapping_sub(next) as i32);
        self.frames += 1;
        if self.frames < 100 {
            return frame;
        }
        // More than 60 ms was never needed in two seconds: catch up in a pause.
        if self.spare > 480 {
            if frame.iter().all(|s| s.unsigned_abs() < 400) {
                self.spare -= SAMPLES as i32;
                return self.pop();
            }
        } else {
            self.measure();
        }
        frame
    }

    fn pop(&mut self) -> Frame {
        let Some(t) = self.next else {
            return [0; SAMPLES];
        };
        self.next = Some(t.wrapping_add(SAMPLES as u32));
        std::array::from_fn(|i| self.pending.remove(&t.wrapping_add(i as u32)).unwrap_or(0))
    }
}

/// What arrived from the other side, for the call record.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Received {
    pub packets: u32,
    /// Packets from another sender or with an unexpected format.
    pub ignored: u32,
    /// Times audio started to arrive later than the buffer allowed for.
    pub delayed: u32,
    /// Longest time without audio, and the time without it until now.
    pub longest_gap_ms: u32,
    pub gap_ms: u32,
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
    received: Received,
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
            received: Received::default(),
        }
    }

    fn receive(&mut self, addr: SocketAddr, p: &[u8]) -> Option<char> {
        if addr.ip() != self.format.addr.ip()
            || addr.port() < 1024
            || p.len() < 12
            || p[0] >> 6 != 2
        {
            self.received.ignored += 1;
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
            self.received.ignored += 1;
            return None;
        }
        if pt == self.format.law.payload() && (1..=960).contains(&data.len()) {
            self.remote = Some(ssrc);
            self.format.addr = addr;
            self.jitter.put(self.format.law, stamp, data);
            self.received.packets += 1;
            self.received.gap_ms = 0;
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
        self.received.gap_ms += 20;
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
        let received = &mut self.received;
        received.longest_gap_ms = received.longest_gap_ms.max(received.gap_ms);
        received.delayed = self.jitter.late;
        Ok((self.jitter.take(), digit))
    }

    fn received(&self) -> Option<Received> {
        Some(self.received)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdp_requires_peer_or_explicit_network_and_rtp_pins_one_sender() {
        let server = Ipv4Addr::new(192, 0, 2, 1);
        let parse = |ip: &str, networks: &[MediaNetwork]| {
            Format::parse(
                &format!("c=IN IP4 {ip}\r\nm=audio 8000 RTP/AVP 0\r\n"),
                server,
                networks,
            )
        };
        let nets = [
            "198.51.100.0/25".parse().unwrap(),
            "10.1.2.3/32".parse().unwrap(),
        ];
        assert!(parse("192.0.2.1", &[]).is_ok());
        assert!(parse("192.0.2.1", &nets).is_ok());
        for ip in ["198.51.100.1", "10.1.2.3"] {
            assert!(parse(ip, &[]).is_err());
            assert!(parse(ip, &nets).is_ok());
        }
        for ip in ["198.51.100.128", "10.1.2.4", "127.0.0.1"] {
            assert_eq!(
                parse(ip, &nets).err(),
                Some("media address not allowed; see --media-network")
            );
        }
        let format = parse("198.51.100.1", &nets).unwrap();
        let mut media = Rtp::new(UdpSocket::bind("127.0.0.1:0").unwrap(), format);
        let mut packet = [128, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 255];
        media.receive("198.51.100.2:9000".parse().unwrap(), &packet);
        media.receive((server, 9000).into(), &packet);
        assert_eq!(media.remote, None);
        let source = "198.51.100.1:9000".parse().unwrap();
        media.receive(source, &packet);
        assert_eq!(media.format.addr, source);
        packet[12] = 0;
        media.receive("198.51.100.1:9001".parse().unwrap(), &packet);
        packet[11] = 2;
        media.receive(source, &packet);
        assert_eq!(media.jitter.pending[&0], 0);
    }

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

    /// Plays `packets` of (arrival frame, timestamp) and returns what was heard.
    fn heard(packets: impl Fn(u32) -> Option<u32>, count: u32, frames: u32) -> Vec<i16> {
        let mut j = Jitter::default();
        let mut out = Vec::new();
        for now in 0..frames {
            for n in (0..count).filter(|&n| packets(n) == Some(now)) {
                // Every packet has its own loud level, never silence.
                j.put(Law::Mu, n * 160, &[n as u8 & 63; 160]);
            }
            out.push(j.take()[0]);
        }
        out
    }

    #[test]
    fn audio_that_becomes_late_is_still_heard() {
        for late in [3, 10, 40, 49] {
            // On time for a second, then `late` frames behind for good.
            let out = heard(|n| Some(if n < 50 { n } else { n + late }), 200, 300);
            let heard = out.iter().filter(|s| **s != 0).count();
            assert_eq!(heard, 200, "{late} frames late");
        }
        // One stall, then the packets that waited arrive together.
        let out = heard(
            |n| Some(if (50..60).contains(&n) { 60 } else { n }),
            200,
            300,
        );
        assert_eq!(out.iter().filter(|s| **s != 0).count(), 200);
        // A single reordered packet neither adds delay nor is lost.
        let out = heard(|n| Some(if n == 50 { 51 } else { n }), 200, 300);
        assert!(out[2..202].iter().all(|s| *s != 0));
    }

    #[test]
    fn delay_shrinks_in_a_pause_after_a_stall() {
        let mut j = Jitter::default();
        for now in 0..500u32 {
            for n in 0..500u32 {
                if now == if (50..60).contains(&n) { 60 } else { n } {
                    j.put(Law::Mu, n * 160, &[255; 160]);
                }
            }
            j.take();
            let spare = j.end.wrapping_sub(j.next.unwrap()) / 160;
            match now {
                70..=150 => assert!(spare >= 9, "{now}: {spare}"),
                400.. => assert!(spare <= 3, "{now}: {spare}"),
                _ => (),
            }
        }
        assert_eq!(j.late, 1);
    }
}
