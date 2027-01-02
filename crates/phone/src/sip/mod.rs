//! One REGISTER and at most one dialog per line. Use rsipstack's codec,
//! address and digest implementations, with a pinned, bounded transport.
#[cfg(test)]
mod tests;
mod wire;

use crate::{
    number,
    rtp::{Format, Rtp},
    Line, Media, Protocol,
};
use anyhow::{bail, ensure, Result};
use rsipstack::sip::Method;
use std::{collections::VecDeque, net::UdpSocket, sync::Arc};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{interval, sleep, timeout, Duration, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use wire::{content, Packet, Wire};

fn id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
fn branch() -> String {
    format!("z9hG4bK{}", id())
}

pub struct Dial {
    pub to: String,
    /// Said after the AI has introduced itself.
    pub about: String,
    /// The task and its facts; empty for a general conversation.
    pub brief: String,
    /// Instead of the line's own language.
    pub language: Option<String>,
    pub started: oneshot::Sender<Started>,
}

/// Where a call is recorded, and how to follow and end it.
pub struct Started {
    pub session: String,
    pub directory: std::path::PathBuf,
    pub hangup: CancellationToken,
    /// Cancelled once the record is complete.
    pub ended: CancellationToken,
}

/// Signalling sends a connection only after answer. Closing the receiver
/// before then abandons warm-up, even during a failed REGISTER or CANCEL.
pub struct Leg {
    pub ready: oneshot::Receiver<()>,
    pub connect: Option<oneshot::Sender<Box<dyn Media>>>,
    pub stop: watch::Sender<Option<&'static str>>,
    pub hangup: CancellationToken,
}

pub trait Handler: Send + Sync {
    fn inbound(
        &self,
        line: &Arc<Line>,
        caller: String,
        missed: Option<&'static str>,
    ) -> Option<Leg>;
    fn outbound(&self, line: &Arc<Line>, dial: Dial, failed: Option<&'static str>) -> Option<Leg>;
}

struct Endpoint {
    line: Arc<Line>,
    wire: Wire,
    domain: String,
    contact: String,
    via: String,
    recent: VecDeque<(Instant, Retired)>,
}

// UDP retransmissions must not start a second session. Keep only transaction
// keys and wire responses; never retain media or the call's admission slot.
enum Retired {
    Incoming {
        id: String,
        branch: String,
        seq: u32,
        response: String,
    },
    Cancelled(Transaction),
    Rejected(Transaction, String),
}

impl Endpoint {
    async fn open(line: Arc<Line>) -> Result<Self> {
        let wire = Wire::connect(&line).await?;
        let local = wire.local;
        let transport = line.protocol.name();
        let domain = format!("{}:{}", line.server, line.port);
        let contact = format!(
            "Contact: <sip:{}@{local};transport={}>\r\n",
            line.username,
            transport.to_lowercase()
        );
        let via = format!("SIP/2.0/{transport} {local};rport");
        Ok(Self {
            line,
            wire,
            domain,
            contact,
            via,
            recent: VecDeque::new(),
        })
    }

    fn remember(&mut self, entry: Retired) {
        if self.recent.len() == 32 {
            self.recent.pop_front();
        }
        self.recent.push_back((Instant::now(), entry));
    }

    async fn reject(&mut self, p: &Packet, status: &str, tag: &str) -> Result<()> {
        let response = p.reply(status, tag, "", "");
        self.wire.send(&response).await?;
        self.remember(Retired::Incoming {
            id: p.get("Call-ID").into(),
            branch: p.branch().into(),
            seq: p.seq,
            response,
        });
        Ok(())
    }

    async fn retransmission(&mut self, p: &Packet) -> Result<bool> {
        if p.method != Method::Invite {
            return Ok(false);
        }
        self.recent
            .retain(|(at, _)| at.elapsed() < Duration::from_secs(32));
        for (_, entry) in &self.recent {
            match entry {
                Retired::Incoming {
                    id,
                    branch,
                    seq,
                    response,
                } if p.code == 0
                    && *id == p.get("Call-ID")
                    && *branch == p.branch()
                    && *seq == p.seq =>
                {
                    self.wire.send(response).await?;
                }
                Retired::Rejected(tx, ack) if p.code >= 300 && tx.matches(p) => {
                    self.wire.send(ack).await?;
                }
                Retired::Cancelled(tx) if p.code >= 200 && tx.matches(p) => {
                    // A successful answer can cross CANCEL. ACK it and end
                    // the dialog without connecting audio or dialling again.
                    let mut ack = tx.ack(p);
                    self.wire.send(&self.request(&ack, "ACK", "", "")).await?;
                    if p.code < 300 {
                        ack.advance();
                        self.wire.send(&self.request(&ack, "BYE", "", "")).await?;
                    }
                }
                _ => continue,
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn rtp(&self) -> Result<UdpSocket> {
        let socket = UdpSocket::bind((self.wire.local.ip(), 0))?;
        socket.set_nonblocking(true)?;
        Ok(socket)
    }

    fn media(&self, sdp: &str) -> Result<Format, &'static str> {
        Format::parse(sdp, self.wire.peer, &self.line.media_networks)
            .inspect_err(|reason| eprintln!("[phone] {reason}"))
    }

    fn address(&self, user: &str) -> String {
        format!("sip:{user}@{}", self.domain)
    }

    fn request_uri(&self, mut address: String) -> String {
        if self.line.protocol == Protocol::Tls {
            address.push_str(";transport=tls");
        }
        address
    }

    fn request(&self, tx: &Transaction, method: &str, extra: &str, body: &str) -> String {
        format!("{method} {} SIP/2.0\r\nVia: {};branch={}\r\nMax-Forwards: 70\r\nFrom: {}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {} {method}\r\n{}{}{}",tx.uri,self.via,tx.branch,tx.from,tx.to,tx.id,tx.seq,tx.routes,extra,content(body))
    }
}

#[derive(Clone)]
struct Transaction {
    id: String,
    seq: u32,
    branch: String,
    uri: String,
    from: String,
    to: String,
    routes: String,
}

impl Transaction {
    fn new(uri: String, from: String, to: String) -> Self {
        Self {
            id: id(),
            seq: 1,
            branch: branch(),
            uri,
            from: format!("<{from}>;tag={}", id()),
            to: format!("<{to}>"),
            routes: String::new(),
        }
    }
    fn advance(&mut self) {
        self.seq = self.seq.wrapping_add(1);
        self.branch = branch();
    }
    fn matches(&self, p: &Packet) -> bool {
        p.get("Call-ID") == self.id && p.seq == self.seq && p.branch() == self.branch
    }
    fn ack(&self, p: &Packet) -> Self {
        let mut ack = self.clone();
        ack.to = p.get("To").to_owned();
        if p.code < 300 {
            ack.branch = branch();
            ack.routes = p.routes(true);
            if let Some(uri) = p.contact() {
                ack.uri = uri;
            }
        }
        ack
    }
}

struct Retry {
    data: String,
    next: Instant,
    delay: Duration,
}

impl Retry {
    async fn send(ep: &mut Endpoint, data: String) -> Result<Self> {
        ep.wire.send(&data).await?;
        let delay = Duration::from_millis(500);
        Ok(Self {
            data,
            next: Instant::now() + delay,
            delay,
        })
    }
    async fn tick(&mut self, ep: &mut Endpoint) -> Result<()> {
        if ep.line.protocol == Protocol::Udp && Instant::now() >= self.next {
            ep.wire.send(&self.data).await?;
            self.delay = (self.delay * 2).min(Duration::from_secs(4));
            self.next = Instant::now() + self.delay;
        }
        Ok(())
    }
}

struct Registration {
    tx: Transaction,
    retry: Option<Retry>,
    challenged: bool,
    expires: u32,
    deadline: Instant,
    registered: bool,
}

impl Registration {
    fn new(ep: &Endpoint) -> Self {
        let aor = ep.address(&ep.line.username);
        Self {
            tx: Transaction::new(
                ep.request_uri(format!("sip:{}", ep.domain)),
                aor.clone(),
                aor,
            ),
            retry: None,
            challenged: false,
            expires: 180,
            deadline: Instant::now(),
            registered: false,
        }
    }
    async fn send(&mut self, ep: &mut Endpoint, auth: &str, expires: u32) -> Result<()> {
        self.tx.advance();
        let extra = format!("{}Expires: {expires}\r\n{auth}", ep.contact);
        let data = ep.request(&self.tx, "REGISTER", &extra, "");
        self.retry = Some(Retry::send(ep, data).await?);
        self.deadline = Instant::now() + Duration::from_secs(12);
        Ok(())
    }
    async fn response(&mut self, ep: &mut Endpoint, p: &Packet) -> Result<()> {
        if self.retry.is_none() || !self.tx.matches(p) || p.code < 200 {
            return Ok(());
        }
        if matches!(p.code, 401 | 407) && !self.challenged {
            self.challenged = true;
            let auth = p.authorization(&ep.line, &self.tx.uri)?;
            return self.send(ep, &auth, self.expires).await;
        }
        // One bounded retry, including registrars that omit Min-Expires. Keep
        // the negotiated interval across digest challenges and renewals.
        if p.code == 423 && self.expires == 180 {
            let minimum = match p.get("Min-Expires") {
                "" => 600,
                value => value.parse()?,
            };
            ensure!(
                minimum > self.expires && minimum <= 3600,
                "unsupported registration interval"
            );
            self.expires = minimum;
            self.challenged = false;
            return self.send(ep, "", self.expires).await;
        }
        let expires = p.expiry().unwrap_or(self.expires).min(self.expires);
        ensure!(p.code == 200 && expires > 0, "registration failed");
        let refresh_ms = if expires >= 600 { 500 } else { 750 };
        self.deadline = Instant::now() + Duration::from_millis(u64::from(expires) * refresh_ms);
        self.retry = None;
        self.registered = true;
        Ok(())
    }
    async fn tick(&mut self, ep: &mut Endpoint) -> Result<()> {
        if let Some(retry) = &mut self.retry {
            ensure!(Instant::now() < self.deadline, "registration timeout");
            retry.tick(ep).await?;
        } else if Instant::now() >= self.deadline {
            self.challenged = false;
            self.send(ep, "", self.expires).await?;
        }
        Ok(())
    }
}

enum State {
    Ringing {
        invite: Packet,
        tag: String,
        answer: String,
    },
    Calling {
        challenged: bool,
        offer: String,
    },
    Answered,
    Talking,
}

struct Dialog {
    tx: Transaction,
    leg: Leg,
    media: Option<UdpSocket>,
    format: Option<Format>,
    state: State,
    deadline: Instant,
    retry: Option<Retry>,
    last: String,
}

impl Dialog {
    async fn incoming(
        ep: &mut Endpoint,
        p: Packet,
        handler: &dyn Handler,
        busy: bool,
    ) -> Result<Option<Self>> {
        let caller = p.caller();
        let line = &ep.line;
        let tag = id();
        // A registered SIP URI can be addressed by login in both fields.
        // Never treat a different dialled number as an alias for this line.
        let for_line = p.target == line.number
            || (p.target == line.username
                && p.party("To").is_some_and(|to| {
                    to == line.number || (to == line.username && number(&to).is_err())
                }));
        if !for_line || p.get("To").contains(";tag=") {
            ep.wire
                .send(&p.reply("404 Not Found", &tag, "", ""))
                .await?;
            return Ok(None);
        }
        let allowed = line.anyone || caller.as_ref().is_some_and(|n| line.callers.contains(n));
        let caller = caller.unwrap_or_else(|| "unknown".into());
        if !allowed || busy {
            let status = if !allowed {
                "403 Forbidden"
            } else {
                "486 Busy Here"
            };
            handler.inbound(line, caller, Some(status));
            ep.reject(&p, status, &tag).await?;
            return Ok(None);
        }
        let format = match ep.media(&p.body) {
            Ok(format) => format,
            Err(reason) => {
                handler.inbound(line, caller, Some(reason));
                ep.reject(&p, "488 Not Acceptable Here", &tag).await?;
                return Ok(None);
            }
        };
        let Some(leg) = handler.inbound(line, caller.clone(), None) else {
            ep.reject(&p, "486 Busy Here", &tag).await?;
            return Ok(None);
        };
        let socket = ep.rtp()?;
        let answer = Format::sdp(socket.local_addr()?, Some(&format));
        let tx = Transaction {
            id: p.get("Call-ID").to_owned(),
            seq: p.seq,
            branch: p.branch().to_owned(),
            uri: p.contact().unwrap_or_else(|| ep.address(&caller)),
            from: format!("{};tag={tag}", p.get("To")),
            to: p.get("From").to_owned(),
            routes: p.routes(false),
        };
        let last = p.reply("180 Ringing", &tag, &ep.contact, "");
        ep.wire.send(&last).await?;
        Ok(Some(Self {
            tx,
            leg,
            media: Some(socket),
            format: Some(format),
            state: State::Ringing {
                invite: p,
                tag,
                answer,
            },
            deadline: Instant::now() + Duration::from_secs(30),
            retry: None,
            last,
        }))
    }
    async fn outgoing(ep: &mut Endpoint, to: String, leg: Leg) -> Result<Self> {
        let socket = ep.rtp()?;
        let offer = Format::sdp(socket.local_addr()?, None);
        let addr = ep.address(&to);
        let tx = Transaction::new(
            ep.request_uri(addr.clone()),
            ep.address(&ep.line.number),
            addr,
        );
        let data = ep.request(&tx, "INVITE", &ep.contact, &offer);
        let retry = Some(Retry::send(ep, data).await?);
        Ok(Self {
            tx,
            leg,
            media: Some(socket),
            format: None,
            state: State::Calling {
                challenged: false,
                offer,
            },
            deadline: Instant::now() + Duration::from_secs(45),
            retry,
            last: String::new(),
        })
    }
    fn connect(&mut self) -> bool {
        self.retry = None;
        self.state = State::Talking;
        if let (Some(send), Some(socket), Some(format)) = (
            self.leg.connect.take(),
            self.media.take(),
            self.format.take(),
        ) {
            return send.send(Box::new(Rtp::new(socket, format))).is_ok();
        }
        false
    }
    fn stop(&self, reason: &'static str) {
        self.leg.stop.send_replace(Some(reason));
    }

    async fn hangup(&mut self, ep: &mut Endpoint, reason: &'static str) -> Result<()> {
        self.stop(reason);
        let data = match &self.state {
            State::Ringing { invite, tag, .. } => {
                return ep.reject(invite, "480 Temporarily Unavailable", tag).await;
            }
            State::Calling { .. } => {
                ep.remember(Retired::Cancelled(self.tx.clone()));
                ep.request(&self.tx, "CANCEL", "", "")
            }
            _ => {
                self.tx.advance();
                ep.request(&self.tx, "BYE", "", "")
            }
        };
        ep.wire.send(&data).await
    }

    async fn tick(&mut self, ep: &mut Endpoint) -> Result<bool> {
        if self.leg.hangup.is_cancelled()
            || (!matches!(self.state, State::Talking) && Instant::now() >= self.deadline)
        {
            self.hangup(ep, "no answer").await?;
            return Ok(false);
        }
        if let State::Ringing {
            invite,
            tag,
            answer,
        } = &self.state
        {
            if self.leg.ready.try_recv().is_ok() {
                self.last = invite.reply("200 OK", tag, &ep.contact, answer);
                self.retry = Some(Retry::send(ep, self.last.clone()).await?);
                self.state = State::Answered;
                self.deadline = Instant::now() + Duration::from_secs(32);
            }
        }
        if let Some(tx) = &mut self.retry {
            tx.tick(ep).await?;
        }
        Ok(true)
    }

    async fn packet(&mut self, ep: &mut Endpoint, p: &Packet) -> Result<bool> {
        if p.get("Call-ID") != self.tx.id {
            return Ok(true);
        }
        if p.code == 0 {
            let belongs = p.in_dialog(&self.tx.to, &self.tx.from);
            match p.method {
                Method::Invite
                    if p.seq == self.tx.seq
                        && p.branch() == self.tx.branch
                        && !self.last.is_empty() =>
                {
                    ep.wire.send(&self.last).await?
                }
                Method::Ack
                    if belongs && matches!(self.state, State::Answered) && p.seq == self.tx.seq =>
                {
                    if !self.connect() {
                        self.hangup(ep, "media unavailable").await?;
                        return Ok(false);
                    }
                }
                Method::Cancel if self.tx.matches(p) => {
                    if let State::Ringing { invite, tag, .. } = &self.state {
                        ep.wire.send(&p.reply("200 OK", tag, "", "")).await?;
                        ep.reject(invite, "487 Request Terminated", tag).await?;
                        self.stop("cancelled by caller");
                        return Ok(false);
                    }
                }
                Method::Bye if belongs => {
                    ep.wire.send(&p.reply("200 OK", &id(), "", "")).await?;
                    self.stop("remote hangup");
                    return Ok(false);
                }
                Method::Ack => (),
                _ => {
                    ep.wire
                        .send(&p.reply("481 Call Does Not Exist", &id(), "", ""))
                        .await?
                }
            }
        } else if p.method == Method::Invite && self.tx.matches(p) {
            let State::Calling { challenged, offer } = &mut self.state else {
                if p.code == 200 && self.last.starts_with("ACK ") {
                    ep.wire.send(&self.last).await?;
                }
                return Ok(true);
            };
            self.retry = None;
            if p.code < 200 {
                return Ok(true);
            }
            let ack = self.tx.ack(p);
            self.last = ep.request(&ack, "ACK", "", "");
            ep.wire.send(&self.last).await?;
            if p.code >= 300 {
                ep.remember(Retired::Rejected(self.tx.clone(), self.last.clone()));
            }
            if matches!(p.code, 401 | 407) && !*challenged {
                let Ok(auth) = p.authorization(&ep.line, &self.tx.uri) else {
                    self.stop("unsupported challenge");
                    return Ok(false);
                };
                *challenged = true;
                self.tx.advance();
                let data = ep.request(&self.tx, "INVITE", &format!("{}{auth}", ep.contact), offer);
                self.retry = Some(Retry::send(ep, data).await?);
            } else if p.code >= 300 {
                self.stop(match p.code {
                    486 => "busy",
                    401 | 403 | 407 => "forbidden",
                    _ => "call rejected",
                });
                return Ok(false);
            } else {
                self.tx.to = ack.to;
                self.tx.uri = ack.uri;
                self.tx.routes = ack.routes;
                self.format = match ep.media(&p.body) {
                    Ok(format) => Some(format),
                    Err(reason) => {
                        // The 2xx was ACKed. End the established dialog with BYE, not CANCEL.
                        self.state = State::Answered;
                        self.hangup(ep, reason).await?;
                        return Ok(false);
                    }
                };
                if !self.connect() {
                    self.hangup(ep, "media unavailable").await?;
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

async fn run(
    ep: &mut Endpoint,
    handler: &dyn Handler,
    commands: &mut mpsc::Receiver<Dial>,
    status: &watch::Sender<bool>,
    shutdown: &CancellationToken,
) -> Result<()> {
    let mut reg = Registration::new(ep);
    let mut active: Option<Dialog> = None;
    let mut tick = interval(Duration::from_millis(40));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut keepalive = Instant::now();
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                if let Some(mut d) = active.take() { d.hangup(ep,"daemon stopped").await?; }
                if reg.registered {reg.send(ep,"",0).await?;}
                return Ok(())
            }
            _ = tick.tick() => {
                reg.tick(ep).await?;
                if reg.registered && keepalive.elapsed() >= Duration::from_secs(20) {
                    ep.wire.send("\r\n\r\n").await?;keepalive=Instant::now();
                }
                if let Some(d) = &mut active { if !d.tick(ep).await? {active=None;} }
            }
            Some(dial) = commands.recv() => {
                if !ep.line.outbound || number(&dial.to).is_err() { continue; }
                let to = dial.to.clone();
                let failed = if !reg.registered {Some("not registered")} else if active.is_some(){Some("busy")} else {None};
                if let Some(leg) = handler.outbound(&ep.line,dial,failed).filter(|_|failed.is_none()) {
                    active=Some(Dialog::outgoing(ep,to,leg).await?);
                }
            }
            packet = ep.wire.read() => {
                let Some(p) = packet? else {continue};
                if p.code!=0 && p.method==Method::Register {
                    reg.response(ep,&p).await?;
                    status.send_replace(reg.registered);
                } else if !reg.registered || ep.retransmission(&p).await? {continue}
                else if p.code==0 && p.method==Method::Options {
                    ep.wire.send(&p.reply("200 OK",&id(),"Allow: INVITE, ACK, BYE, CANCEL, OPTIONS\r\n","")).await?;
                } else if p.code==0 && p.method==Method::Invite && !active.as_ref().is_some_and(|d|d.tx.id==p.get("Call-ID")) {
                    if let Some(d)=Dialog::incoming(ep,p,handler,active.is_some()).await? {active=Some(d);}
                } else if let Some(d)=&mut active {
                    if !d.packet(ep,&p).await? {active=None;}
                }
            }
        }
    }
}

pub async fn serve(
    line: Arc<Line>,
    handler: Arc<dyn Handler>,
    mut commands: mpsc::Receiver<Dial>,
    status: watch::Sender<bool>,
    shutdown: CancellationToken,
) -> Result<()> {
    line.validate()?;
    let mut delay = 1;
    loop {
        let connect = timeout(Duration::from_secs(8), Endpoint::open(line.clone()));
        let result = tokio::select! { _ = shutdown.cancelled()=>return Ok(()), r=connect=>r };
        if let Ok(Ok(mut ep)) = result {
            let _ = run(&mut ep, handler.as_ref(), &mut commands, &status, &shutdown).await;
            if status.send_replace(false) {
                delay = 1;
            }
        }
        if shutdown.is_cancelled() {
            return Ok(());
        }
        let retry = sleep(Duration::from_secs(delay));
        tokio::pin!(retry);
        loop {
            tokio::select! {
                _=shutdown.cancelled()=>return Ok(()),
                _=&mut retry=>break,
                cmd=commands.recv()=>match cmd {
                    Some(dial)=>{ handler.outbound(&line,dial,Some("not registered")); },
                    None=>bail!("phone control closed"),
                }
            }
        }
        delay = (delay * 2).min(60);
    }
}
