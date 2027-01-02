//! A line uses one connected socket for both directions. In particular a Via,
//! Contact or Route from the network can never select a new network peer.
use super::{id, Line, Protocol};
use anyhow::{bail, ensure, Context, Result};
use rsipstack::dialog::authenticate::compute_digest;
use rsipstack::sip::{
    headers::{
        auth::{Algorithm, AuthQop, Qop, Scheme},
        typed,
    },
    HasHeaders, Method, SipMessage,
};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{lookup_host, TcpStream, UdpSocket};
use tokio::time::{timeout, Duration};
use tokio_rustls::{rustls, TlsConnector};

const LIMIT: usize = 32 * 1024;
trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}
enum Socket {
    Datagram(UdpSocket),
    Stream(Box<dyn Duplex>, Vec<u8>),
}
pub struct Wire {
    pub local: SocketAddr,
    pub peer: Ipv4Addr,
    socket: Socket,
}

impl Wire {
    pub async fn connect(line: &Line) -> Result<Self> {
        let peer = lookup_host((line.server.as_str(), line.port))
            .await?
            .find_map(|a| match a {
                SocketAddr::V4(a) => Some(*a.ip()),
                _ => None,
            })
            .context("no IPv4 address")?;
        let addr = (peer, line.port);
        let (local, socket) = if line.protocol == Protocol::Udp {
            let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
            s.connect(addr).await?;
            (s.local_addr()?, Socket::Datagram(s))
        } else {
            let tcp = TcpStream::connect(addr).await?;
            let local = tcp.local_addr()?;
            let stream: Box<dyn Duplex> = if line.protocol == Protocol::Tls {
                let roots = rustls::RootCertStore::from_iter(
                    webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
                );
                let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots)
                .with_no_client_auth();
                let name = rustls::pki_types::ServerName::try_from(line.server.clone())?;
                Box::new(TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await?)
            } else {
                Box::new(tcp)
            };
            (local, Socket::Stream(stream, Vec::new()))
        };
        Ok(Self {
            local,
            peer,
            socket,
        })
    }

    pub async fn send(&mut self, data: &str) -> Result<()> {
        timeout(Duration::from_secs(2), async {
            match &mut self.socket {
                Socket::Datagram(s) => s.send(data.as_bytes()).await.map(|_| ()),
                Socket::Stream(s, _) => s.write_all(data.as_bytes()).await,
            }
        })
        .await??;
        Ok(())
    }

    // Cancellation-safe: partial stream frames stay on the connection across ticks.
    pub async fn read(&mut self) -> Result<Option<Packet>> {
        let bytes = match &mut self.socket {
            Socket::Datagram(s) => {
                let mut buf = vec![0; LIMIT + 1];
                let n = s.recv(&mut buf).await?;
                buf.truncate(n);
                if n > LIMIT || size(&buf, false).ok().flatten() != Some(n) {
                    return Ok(None);
                }
                buf
            }
            Socket::Stream(s, buf) => loop {
                while buf.starts_with(b"\r\n") {
                    buf.drain(..2);
                }
                if let Some(n) = size(buf, true)? {
                    if buf.len() >= n {
                        break buf.drain(..n).collect::<Vec<_>>();
                    }
                }
                let mut part = [0; 4096];
                let n = s.read(&mut part).await?;
                ensure!(n != 0, "SIP connection closed");
                buf.extend_from_slice(&part[..n]);
            },
        };
        Ok(Packet::parse(&bytes))
    }
}

fn size(buf: &[u8], stream: bool) -> Result<Option<usize>> {
    let Some(pos) = buf.windows(4).position(|p| p == b"\r\n\r\n") else {
        ensure!(buf.len() < LIMIT, "oversized headers");
        return Ok(None);
    };
    let mut length = None;
    for (i, line) in std::str::from_utf8(&buf[..pos])?.split("\r\n").enumerate() {
        ensure!(
            i < 128 && line.len() <= 4096 && !line.chars().any(|c| c.is_control() && c != '\t'),
            "bad header"
        );
        if i == 0 {
            continue;
        }
        let (name, value) = line.split_once(':').context("malformed header")?;
        if name.trim().eq_ignore_ascii_case("content-length")
            || name.trim().eq_ignore_ascii_case("l")
        {
            ensure!(length.is_none(), "duplicate length");
            length = Some(value.trim().parse::<usize>()?);
        }
    }
    ensure!(!stream || length.is_some(), "missing length");
    let n = (pos + 4).saturating_add(length.unwrap_or(buf.len() - pos - 4));
    ensure!(n <= LIMIT, "oversized SIP message");
    Ok(Some(n))
}

pub struct Packet {
    pub method: Method,
    pub code: u16,
    pub seq: u32,
    pub target: String,
    pub body: String,
    message: SipMessage,
}

impl Packet {
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        let message = SipMessage::try_from(bytes).ok()?;
        let header = |name: &str| {
            message
                .headers()
                .iter()
                .find(|h| h.name().eq_ignore_ascii_case(name))
                .map(|h| h.value())
        };
        for name in ["From", "To", "Call-ID", "CSeq", "Via"] {
            if header(name)?.is_empty() {
                return None;
            }
        }
        let seq = typed::CSeq::parse(header("CSeq")?).ok()?;
        let (code, target, body) = match &message {
            SipMessage::Request(r) if r.method == seq.method => {
                (0, r.uri.user().unwrap_or_default().to_owned(), &r.body)
            }
            SipMessage::Response(r) => (r.status_code.code(), String::new(), &r.body),
            _ => return None,
        };
        let body = std::str::from_utf8(body).ok()?.to_owned();
        Some(Self {
            method: seq.method,
            code,
            seq: seq.seq,
            target,
            body,
            message,
        })
    }

    pub fn get(&self, name: &str) -> &str {
        self.message
            .headers()
            .iter()
            .find(|h| h.name().eq_ignore_ascii_case(name))
            .map_or("", |h| h.value())
    }

    pub fn branch(&self) -> &str {
        self.get("Via")
            .split(';')
            .find_map(|s| s.trim().strip_prefix("branch="))
            .unwrap_or("")
    }

    pub fn party(&self, name: &str) -> Option<String> {
        let party = typed::From::parse(self.get(name)).ok()?;
        party.uri.user().map(str::to_owned)
    }

    pub fn caller(&self) -> Option<String> {
        // Some PBXs forward the numeric From even when identity is withheld.
        for header in self.message.headers().iter() {
            if header.name().eq_ignore_ascii_case("Privacy")
                && header.value().split([';', ',']).any(|token| {
                    matches!(
                        token.trim().to_ascii_lowercase().as_str(),
                        "id" | "user" | "header"
                    )
                })
            {
                return None;
            }
        }
        self.party("From").filter(|s| crate::number(s).is_ok())
    }

    // Match dialog tags, not display names or angle-bracket formatting.
    pub fn in_dialog(&self, remote: &str, local: &str) -> bool {
        let tag = |value: &str| typed::From::parse(value).ok()?.tag().cloned();
        tag(remote).is_some_and(|t| Some(t) == tag(self.get("From")))
            && tag(local).is_some_and(|t| Some(t) == tag(self.get("To")))
    }

    pub fn contact(&self) -> Option<String> {
        let uri = typed::Contact::parse(self.get("Contact"))
            .ok()?
            .uri
            .to_string();
        (uri.starts_with("sip:") && !uri.chars().any(char::is_whitespace)).then_some(uri)
    }

    pub fn expiry(&self) -> Option<u32> {
        typed::Contact::parse(self.get("Contact"))
            .ok()
            .and_then(|c| c.expires())
            .or_else(|| self.get("Expires").parse().ok())
    }

    pub fn routes(&self, reverse: bool) -> String {
        let mut routes: Vec<_> = self
            .message
            .headers()
            .iter()
            .filter(|h| h.name().eq_ignore_ascii_case("Record-Route"))
            .map(|h| format!("Route: {}\r\n", h.value()))
            .collect();
        if reverse {
            routes.reverse();
        }
        routes.concat()
    }

    pub fn reply(&self, status: &str, tag: &str, extra: &str, body: &str) -> String {
        let mut data = format!("SIP/2.0 {status}\r\n");
        for h in self
            .message
            .headers()
            .iter()
            .filter(|h| matches!(h.name(), "Via" | "Record-Route"))
        {
            data.push_str(&format!("{}: {}\r\n", h.name(), h.value()));
        }
        let mut to = self.get("To").to_owned();
        if !to.contains(";tag=") {
            to.push_str(&format!(";tag={tag}"));
        }
        data.push_str(&format!(
            "From: {}\r\nTo: {to}\r\nCall-ID: {}\r\nCSeq: {}\r\n{extra}{}",
            self.get("From"),
            self.get("Call-ID"),
            self.get("CSeq"),
            content(body)
        ));
        data
    }

    pub fn authorization(&self, line: &Line, uri: &str) -> Result<String> {
        let (challenge, name) = match self.code {
            401 => ("WWW-Authenticate", "Authorization"),
            407 => ("Proxy-Authenticate", "Proxy-Authorization"),
            _ => bail!("not a challenge"),
        };
        let c = typed::WwwAuthenticate::parse(self.get(challenge))
            .ok()
            .context("invalid challenge")?;
        ensure!(
            c.scheme == Scheme::Digest && c.qop != Some(Qop::AuthInt),
            "unsupported challenge"
        );
        let algorithm = c.algorithm.unwrap_or(Algorithm::Md5);
        ensure!(
            matches!(algorithm, Algorithm::Md5 | Algorithm::Sha256),
            "unsupported digest"
        );
        let qop = c.qop.map(|_| AuthQop::Auth {
            cnonce: id(),
            nc: 1,
        });
        let user = &line.username;
        let response = compute_digest(
            user,
            &line.password,
            &c.realm,
            &c.nonce,
            &self.method,
            uri,
            algorithm,
            qop.as_ref(),
        );
        for s in [&c.realm, &c.nonce, c.opaque.as_ref().unwrap_or(&c.nonce)] {
            ensure!(!s.contains(['"', '\\']), "invalid digest field");
        }
        let mut value = format!("{name}: Digest username=\"{user}\", realm=\"{}\", nonce=\"{}\", uri=\"{uri}\", response=\"{response}\", algorithm={}",c.realm,c.nonce,if algorithm==Algorithm::Md5 {"MD5"} else {"SHA-256"});
        if let Some(q) = qop {
            value.push_str(&format!(", {q}"));
        }
        if let Some(o) = c.opaque {
            value.push_str(&format!(", opaque=\"{o}\""));
        }
        Ok(value + "\r\n")
    }
}

pub fn content(body: &str) -> String {
    let mime = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!("{mime}Content-Length: {}\r\n\r\n{body}", body.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn withheld_identity_never_selects_a_previous_call() {
        for (privacy, withheld) in [
            ("none", false),
            ("id", true),
            ("user;critical", true),
            ("Header", true),
        ] {
            let raw = format!("INVITE sip:5550100@127.0.0.1 SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1;branch=z9hG4bKtest\r\nFrom: <sip:5550102@127.0.0.1>;tag=test\r\nTo: <sip:5550100@127.0.0.1>\r\nCall-ID: test\r\nCSeq: 1 INVITE\r\nPrivacy: {privacy}\r\nContent-Length: 0\r\n\r\n");
            let caller = Packet::parse(raw.as_bytes()).unwrap().caller();
            assert_eq!(caller.as_deref(), (!withheld).then_some("5550102"));
        }
    }

    #[test]
    fn framing_bounds_and_pipelining() {
        assert!(size(&[0; LIMIT], true).is_err());
        assert!(size(b"bad\r\nl: 4\r\nContent-Length: 2\r\n\r\n", false).is_err());
        assert!(size(b"bad\r\nContent-Length: 9999999999999\r\n\r\n", true).is_err());
        assert_eq!(size(b"abc\r\nl: 3\r\n\r\nxxxy", true).unwrap(), Some(16));
    }
}
