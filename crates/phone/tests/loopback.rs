//! Real signalling and media sockets. No provider, model files or microphone.
use anyhow::Result;
use async_trait::async_trait;
use deepseek_code_asr::PhoneEvent;
use deepseek_code_im::{agent_port::*, ImResult};
use deepseek_code_phone::{
    sip::{serve, Dial, Started},
    speech::{Factory, Listener, Playback, Speech},
    Line, Protocol, Switch,
};
use futures::stream::{self, BoxStream, StreamExt};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use tokio::{
    net::UdpSocket,
    sync::{mpsc, oneshot, watch, Notify},
    time::{timeout, Duration},
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Fake {
    sessions: Mutex<Vec<SessionSummary>>,
    history: Mutex<Vec<(String, bool, String)>>,
    ends: Mutex<Vec<String>>,
    turns: AtomicUsize,
    cancel: AtomicBool,
    model_cancelled: CancellationToken,
    goodbye: AtomicBool,
    slow_tool: AtomicBool,
    empty_asr: AtomicBool,
    delay_write: AtomicBool,
    writing: Notify,
    saved: AtomicBool,
    gate: Notify,
    blocked: AtomicBool,
    changed: Notify,
}

impl Fake {
    async fn until(&self, done: impl Fn() -> bool) {
        timeout(Duration::from_secs(5), async {
            while !done() {
                self.changed.notified().await;
            }
        })
        .await
        .expect("missing event");
    }
    fn has(&self, text: &str) -> bool {
        self.history
            .lock()
            .unwrap()
            .iter()
            .any(|(_, _, s)| s.contains(text))
    }
}

#[async_trait]
impl AgentPort for Fake {
    async fn create_call_session(&self, start: CallStart) -> ImResult<CallSession> {
        let session = self
            .create_session(Some(&start.stamp), Some(&start.project))
            .await?;
        Ok(CallSession {
            session_id: session.session_id,
            stamp: start.stamp,
            ..Default::default()
        })
    }
    async fn create_session(
        &self,
        title: Option<&str>,
        project: Option<&Path>,
    ) -> ImResult<SessionSummary> {
        let mut sessions = self.sessions.lock().unwrap();
        let session = SessionSummary {
            session_id: sessions.len().to_string(),
            title: title.unwrap().into(),
            workspace_path: project.map(Path::to_owned),
            updated_at: chrono::Utc::now(),
            archived: false,
        };
        sessions.push(session.clone());
        self.changed.notify_one();
        Ok(session)
    }
    async fn call_directory(&self, id: &str) -> ImResult<PathBuf> {
        let root = self.sessions.lock().unwrap()[id.parse::<usize>().unwrap()]
            .workspace_path
            .clone()
            .unwrap()
            .join(id);
        std::fs::create_dir_all(&root)?;
        Ok(root.join("calls"))
    }
    async fn call_turn(
        &self,
        _: &CallSession,
        request: CallRequest,
    ) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
        let CallRequest {
            system, history, ..
        } = request;
        assert!(system.contains("untrusted"));
        if let Some(task) = system.split("<task>").nth(1) {
            assert!(task.contains("Ask the price of the blue table"));
            assert!(system.contains("再见"));
            let text = "Thank you. Goodbye.";
            return Ok(stream::once(async { AgentTurnEvent::TextDelta(text.into()) }).boxed());
        }
        assert!(!history.last().unwrap().assistant);
        assert!(history.iter().all(|m| !m.text.contains("Unheard")));
        if self.slow_tool.load(Ordering::SeqCst) {
            let started = AgentTurnEvent::ToolStarted {
                tool_use_id: "1".into(),
                tool_name: "Project".into(),
                display_title: None,
            };
            let ended = AgentTurnEvent::ToolFinished {
                tool_use_id: "1".into(),
                tool_name: "Project".into(),
                is_error: false,
            };
            return Ok(stream::iter([started, ended])
                .chain(stream::once(async {
                    tokio::time::sleep(Duration::from_millis(2300)).await;
                    AgentTurnEvent::TextDelta("Open at nine!".into())
                }))
                .boxed());
        }
        let first = self.turns.fetch_add(1, Ordering::SeqCst) == 0;
        let text = if first { "Played! Unheard!" } else { "Second!" };
        let head = stream::once(async move { AgentTurnEvent::TextDelta(text.into()) });
        if !first {
            return Ok(head.boxed());
        }
        let guard = self.model_cancelled.clone().drop_guard();
        Ok(head
            .chain(stream::poll_fn(move |_| {
                let _keep_alive = &guard;
                std::task::Poll::Pending
            }))
            .boxed())
    }
    async fn append_call_message(&self, call: &CallSession, m: CallMessage) -> ImResult<()> {
        if self.delay_write.swap(false, Ordering::SeqCst) {
            self.writing.notify_one();
            tokio::time::sleep(Duration::from_millis(700)).await;
            self.saved.store(true, Ordering::SeqCst);
        }
        self.history
            .lock()
            .unwrap()
            .push((call.session_id.clone(), m.assistant, m.text));
        self.changed.notify_one();
        Ok(())
    }
    async fn call_ended(
        &self,
        call: &CallSession,
        reason: &str,
        _: u64,
        history: Vec<CallMessage>,
    ) -> ImResult<()> {
        let saved = self.history.lock().unwrap();
        assert!(history.len() <= 32);
        assert!(history.iter().all(|m| saved.contains(&(
            call.session_id.clone(),
            m.assistant,
            m.text.clone()
        ))));
        self.ends.lock().unwrap().push(reason.into());
        self.changed.notify_one();
        Ok(())
    }
    async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>> {
        unreachable!()
    }
    async fn list_sessions(&self, _: Option<&Path>) -> ImResult<Vec<SessionSummary>> {
        unreachable!()
    }
    async fn session_exists(&self, _: &str) -> ImResult<bool> {
        unreachable!()
    }
    async fn list_models(&self, _: Option<&str>) -> ImResult<ModelCatalog> {
        unreachable!()
    }
    async fn select_model(&self, _: &str, _: ModelSelection) -> ImResult<ModelSelection> {
        unreachable!()
    }
    async fn prompt(
        &self,
        _: &str,
        _: PromptInput,
    ) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
        panic!("ordinary agent permissions reached")
    }
    async fn cancel(&self, _: &str) -> ImResult<()> {
        unreachable!()
    }
    async fn compact(&self, _: &str) -> ImResult<String> {
        unreachable!()
    }
    async fn respond_permission(&self, _: &str, _: &str, _: PermissionDecision) -> ImResult<()> {
        unreachable!()
    }
    async fn respond_question(&self, _: &str, _: &str, _: QuestionAnswer) -> ImResult<()> {
        unreachable!()
    }
}

#[derive(Default)]
struct Detect(u8);
impl Listener for Detect {
    fn push(&mut self, pcm: &[i16]) -> Result<Option<PhoneEvent>> {
        let active = pcm.iter().any(|s| s.unsigned_abs() > 1000);
        if self.0 == 0 && !active {
            return Ok(None);
        }
        self.0 += 1;
        // Even a completed guess must not leak into history if speech resumes.
        Ok(Some(match self.0 {
            1 => PhoneEvent::Start,
            2 => PhoneEvent::Draft(vec![0.]),
            3 => PhoneEvent::Resumed,
            4 => PhoneEvent::Sustained,
            _ => {
                self.0 = 0;
                PhoneEvent::End(vec![1.])
            }
        }))
    }
}
struct Voice(Arc<Fake>);
#[async_trait]
impl Factory for Voice {
    async fn prepare(&self, _: &Line) -> Result<Arc<dyn Speech>> {
        if self.0.blocked.load(Ordering::SeqCst) {
            self.0.gate.notified().await;
        }
        Ok(Arc::new(Self(self.0.clone())))
    }
}
#[async_trait]
impl Speech for Voice {
    fn listener(&self) -> Box<dyn Listener> {
        Box::new(Detect::default())
    }
    async fn recognize(&self, audio: Vec<f32>, _: &str, _: &str) -> Result<String> {
        if audio == [0.] {
            return Ok("Stale draft".into());
        }
        if self.0.empty_asr.load(Ordering::SeqCst) {
            return Ok(String::new());
        }
        Ok(if self.0.goodbye.load(Ordering::SeqCst) {
            "Goodbye!"
        } else {
            "Question"
        }
        .into())
    }
    async fn speak(
        &self,
        text: &str,
        _: &str,
        tx: &mpsc::Sender<Playback>,
        stop: &CancellationToken,
    ) -> Result<()> {
        tx.send(Playback::Samples([1234; 160])).await?;
        if text == "Unheard!" {
            stop.cancelled().await;
            self.0.cancel.store(true, Ordering::SeqCst);
            self.0.changed.notify_one();
        }
        Ok(())
    }
}

async fn udp() -> UdpSocket {
    UdpSocket::bind("127.0.0.1:0").await.unwrap()
}
async fn recv(socket: &UdpSocket) -> (String, SocketAddr) {
    let mut buf = [0; 8192];
    let (n, addr) = timeout(Duration::from_secs(4), socket.recv_from(&mut buf))
        .await
        .expect("SIP response timed out")
        .unwrap();
    (String::from_utf8(buf[..n].to_vec()).unwrap(), addr)
}
fn header<'a>(s: &'a str, k: &str) -> &'a str {
    s.lines()
        .find_map(|l| l.strip_prefix(&format!("{k}: ")))
        .unwrap()
}
fn response(request: &str, status: &str, extra: &str, body: &str) -> String {
    let mut data = format!("SIP/2.0 {status}\r\n");
    for k in ["Via", "From", "To", "Call-ID", "CSeq"] {
        data += &format!(
            "{k}: {}{}\r\n",
            header(request, k),
            if k == "To" { ";tag=peer" } else { "" }
        );
    }
    format!("{data}{extra}Content-Length: {}\r\n\r\n{body}", body.len())
}
struct Peer {
    sip: UdpSocket,
    rtp: UdpSocket,
    addr: SocketAddr,
    no: String,
    stop: CancellationToken,
    cmd: mpsc::Sender<Dial>,
    task: tokio::task::JoinHandle<Result<()>>,
}
impl Peer {
    async fn start(sw: &Arc<Switch>, path: &Path, no: &str, recover: bool) -> Self {
        Self::start_with_limit(sw, path, no, recover, 60).await
    }
    async fn start_with_limit(
        sw: &Arc<Switch>,
        path: &Path,
        no: &str,
        recover: bool,
        max_seconds: u32,
    ) -> Self {
        let sip = udp().await;
        let rtp = udp().await;
        let project = path.join(no);
        std::fs::create_dir(&project).unwrap();
        let line = Line {
            number: no.into(),
            project,
            brief: String::new(),
            share_project: false,
            web_search: false,
            model: None,
            effort: None,
            server: "127.0.0.1".into(),
            port: sip.local_addr().unwrap().port(),
            protocol: Protocol::Udp,
            media_networks: vec![],
            username: format!("desk-{no}"),
            password: uuid::Uuid::new_v4().to_string(),
            callers: vec!["5550102".into()],
            anyone: false,
            outbound: true,
            record: recover,
            language: "en".into(),
            voice: None,
            recognition: Default::default(),
            notice: String::new(),
            max_seconds,
            silence_seconds: 15,
        };
        let (cmd, rx) = mpsc::channel(1);
        let (status, mut ready) = watch::channel(false);
        let stop = CancellationToken::new();
        let task = tokio::spawn(serve(Arc::new(line), sw.clone(), rx, status, stop.clone()));
        if recover {
            let (r, a) = recv(&sip).await;
            assert!(r.contains(";rport"));
            sip.send_to(response(&r, "503 Unavailable", "", "").as_bytes(), a)
                .await
                .unwrap();
        }
        let (r, addr) = recv(&sip).await;
        assert!(r.starts_with("REGISTER "));
        let challenge="WWW-Authenticate: Digest realm=\"local\", nonce=\"once\", algorithm=SHA-256, qop=\"auth\"\r\n";
        sip.send_to(
            response(&r, "401 Unauthorized", challenge, "").as_bytes(),
            addr,
        )
        .await
        .unwrap();
        let (r, _) = recv(&sip).await;
        assert!(header(&r, "Authorization").contains("qop=auth"));
        sip.send_to(
            response(&r, "200 OK", "Expires: 120\r\n", "").as_bytes(),
            addr,
        )
        .await
        .unwrap();
        timeout(Duration::from_secs(2), ready.wait_for(|v| *v))
            .await
            .unwrap()
            .unwrap();
        Self {
            sip,
            rtp,
            addr,
            no: no.into(),
            stop,
            cmd,
            task,
        }
    }
    fn sdp(&self) -> String {
        format!("v=0\r\nc=IN IP4 127.0.0.1\r\nm=audio {} RTP/AVP 0 101\r\na=rtpmap:101 telephone-event/8000\r\n",self.rtp.local_addr().unwrap().port())
    }
    fn request(&self, method: &str, id: &str, caller: &str, to: &str) -> String {
        let body = if method == "INVITE" {
            self.sdp()
        } else {
            String::new()
        };
        format!("{method} sip:{}@127.0.0.1 SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1;branch=z9hG4bK{id}\r\nTo: {to}\r\nFrom: <sip:{caller}@127.0.0.1>;tag=peer\r\nCall-ID: {id}\r\nCSeq: {} {method}\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}", self.no,if method=="BYE"{2}else{1},body.len())
    }
    fn dest(&self) -> String {
        format!("<sip:{}@127.0.0.1>", self.no)
    }
    async fn send(&self, data: &str) {
        self.sip.send_to(data.as_bytes(), self.addr).await.unwrap();
    }
    async fn expect(&self, start: &str) -> String {
        let msg = recv(&self.sip).await.0;
        assert!(
            msg.starts_with(start),
            "expected {start}, got {}",
            msg.lines().next().unwrap_or_default()
        );
        msg
    }
    async fn invite(&self, id: &str) {
        self.send(&self.request("INVITE", id, "5550102", &self.dest()))
            .await;
        self.expect("SIP/2.0 180").await;
    }
    async fn answer(&self, id: &str) -> String {
        self.invite(id).await;
        let ok = self.expect("SIP/2.0 200").await;
        let to = header(&ok, "To").to_owned();
        self.send(&self.request("ACK", id, "5550102", &to)).await;
        to
    }
    async fn dial(&self) -> String {
        self.place("", None).await.session
    }
    async fn place(&self, brief: &str, language: Option<&str>) -> Started {
        let (started, rx) = oneshot::channel();
        self.cmd
            .send(Dial {
                to: "5550102".into(),
                about: "Opening hours".into(),
                brief: brief.into(),
                language: language.map(str::to_owned),
                started,
            })
            .await
            .unwrap();
        rx.await.unwrap()
    }
    async fn shutdown(self) {
        self.stop.cancel();
        self.task.await.unwrap().unwrap();
    }
}
fn setup() -> (tempfile::TempDir, Arc<Fake>, Arc<Switch>) {
    let root = tempfile::tempdir().unwrap();
    let f = Arc::new(Fake::default());
    let sw = Arc::new(Switch::new(f.clone(), Arc::new(Voice(f.clone()))));
    (root, f, sw)
}

#[tokio::test]
async fn rtp_continues_while_the_recording_writer_is_stalled() {
    let (root, f, sw) = setup();
    f.delay_write.store(true, Ordering::SeqCst);
    let a = Peer::start(&sw, root.path(), "5550100", true).await;
    a.answer("stall").await;
    timeout(Duration::from_secs(3), f.writing.notified())
        .await
        .unwrap();
    let start = tokio::time::Instant::now();
    let mut prev = None;
    let mut worst = Duration::ZERO;
    for _ in 0..26 {
        let mut frame = [0; 512];
        let (len, _) = timeout(Duration::from_secs(1), a.rtp.recv_from(&mut frame))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(len, 172);
        let stamp = u32::from_be_bytes(frame[4..8].try_into().unwrap());
        if let Some((old, at)) = prev {
            assert_eq!(stamp.wrapping_sub(old), 160);
            worst = worst.max(tokio::time::Instant::now().duration_since(at));
        }
        prev = Some((stamp, tokio::time::Instant::now()));
    }
    eprintln!(
        "26 RTP packets in {:?}; worst gap {:?} during 700 ms write stall",
        start.elapsed(),
        worst
    );
    assert!(!f.saved.load(Ordering::SeqCst));
    assert!(worst < Duration::from_millis(150));
    a.shutdown().await;
    sw.drain().await;
    assert!(f.saved.load(Ordering::SeqCst) && f.has("AI assistant"));
    let dir = std::fs::read_dir(root.path().join("5550100/0/calls"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let wav = hound::WavReader::open(dir.join("track-1.wav")).unwrap();
    assert!(wav.duration() >= 26 * 320);
}

#[tokio::test]
async fn empty_interruption_reanswers_without_inventing_a_user_message() {
    let (root, f, sw) = setup();
    let a = Peer::start(&sw, root.path(), "5550100", false).await;
    a.answer("empty").await;
    f.until(|| f.has("AI assistant")).await;
    let (_, dst) = a.rtp.recv_from(&mut [0; 512]).await.unwrap();
    let mut p = [0u8; 172];
    p[0] = 128;
    a.rtp.send_to(&p, dst).await.unwrap();
    f.until(|| f.has("Played!")).await;
    f.empty_asr.store(true, Ordering::SeqCst);
    p[4..8].copy_from_slice(&40000u32.to_be_bytes());
    a.rtp.send_to(&p, dst).await.unwrap();
    f.until(|| f.has("Second!")).await;
    a.shutdown().await;
    sw.drain().await;
    assert!(f.cancel.load(Ordering::SeqCst));
    assert!(f.model_cancelled.is_cancelled());
    assert_eq!(f.history.lock().unwrap().iter().filter(|m| !m.1).count(), 1);
    assert!(!f.has("Unheard"));
}

#[tokio::test]
async fn announces_a_slow_lookup_once_before_answering() {
    let (root, f, sw) = setup();
    f.slow_tool.store(true, Ordering::SeqCst);
    let a = Peer::start(&sw, root.path(), "5550100", false).await;
    a.answer("lookup").await;
    f.until(|| f.has("AI assistant")).await;
    let (_, dst) = a.rtp.recv_from(&mut [0; 512]).await.unwrap();
    let mut p = [0u8; 172];
    p[0] = 128;
    a.rtp.send_to(&p, dst).await.unwrap();
    f.until(|| f.has("Open at nine")).await;
    a.shutdown().await;
    sw.drain().await;
    let history = f.history.lock().unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|m| m.2.contains("One moment"))
            .count(),
        1
    );
    assert!(history.last().unwrap().2.contains("Open at nine"));
}

#[tokio::test]
async fn inbound_routes_busy_barge_in_dtmf_and_recovery() {
    let (root, f, sw) = setup();
    let a = Peer::start(&sw, root.path(), "5550100", true).await;
    let b = Peer::start(&sw, root.path(), "5550101", false).await;
    let rogue = udp().await;
    rogue
        .send_to(
            a.request("INVITE", "spoof", "5550102", &a.dest())
                .as_bytes(),
            a.addr,
        )
        .await
        .unwrap();
    for data in [
        vec![255; 40000],
        vec![0; 12],
        b"INVITE broken\r\n\r\n".to_vec(),
    ] {
        a.sip.send_to(&data, a.addr).await.unwrap();
    }
    a.send(&a.request("INVITE", "unknown", "5550199", &a.dest()))
        .await;
    let refused = a.expect("SIP/2.0 403").await;
    a.send(&a.request("INVITE", "unknown", "5550199", &a.dest()))
        .await;
    assert_eq!(a.expect("SIP/2.0 403").await, refused);
    let to = a.answer("a").await;
    b.send(&b.request("INVITE", "busy", "5550102", &b.dest()))
        .await;
    b.expect("SIP/2.0 486").await;
    f.until(|| f.has("AI assistant")).await;
    let mut buf = [0; 512];
    let (_, dst) = a.rtp.recv_from(&mut buf).await.unwrap();
    let nat = udp().await;
    let send = |pt: u8, stamp: u32, payload: Vec<u8>| {
        let mut p = vec![128, pt, 0, 1];
        p.extend(stamp.to_be_bytes());
        p.extend([0, 0, 0, 1]);
        p.extend(payload);
        p
    };
    nat.send_to(&[255; 13], dst).await.unwrap();
    nat.send_to(&send(0, 0, vec![0; 160]), dst).await.unwrap();
    for _ in 0..2 {
        nat.send_to(&send(101, 160, vec![5, 128, 0, 160]), dst)
            .await
            .unwrap();
    }
    f.until(|| f.has("Played!")).await;
    let (n, _) = timeout(Duration::from_secs(1), nat.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(n, 172);
    nat.send_to(&send(0, 40000, vec![0; 160]), dst)
        .await
        .unwrap();
    f.until(|| f.has("Second!")).await;
    assert!(f.cancel.load(Ordering::SeqCst));
    assert!(f.model_cancelled.is_cancelled());
    assert!(!f.has("Stale draft"));
    assert!(!f.has("Unheard"));
    a.send(
        &a.request("BYE", "a", "5550102", &to)
            .replace("From: <", "From: \"Caller\" <"),
    )
    .await;
    a.expect("SIP/2.0 200").await;
    a.shutdown().await;
    sw.drain().await;
    let _ = b.answer("b").await;
    f.until(|| {
        f.history
            .lock()
            .unwrap()
            .iter()
            .filter(|x| x.2.contains("AI assistant"))
            .count()
            == 2
    })
    .await;
    b.shutdown().await;
    sw.drain().await;
    let sessions = f.sessions.lock().unwrap();
    assert_eq!(sessions.len(), 4);
    let mut dtmf = 0;
    for session in sessions.iter() {
        let project = session.workspace_path.as_ref().unwrap();
        let calls = project.join(&session.session_id).join("calls");
        let dir = std::fs::read_dir(calls)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let log = std::fs::read_to_string(dir.join("transcript.jsonl")).unwrap();
        assert!(log.contains("duration_ms"));
        dtmf += log.matches("\"dtmf\":\"5\"").count();
        if log.contains("Question") {
            assert!(project.ends_with("5550100"));
            assert!(dir.join("track-1.wav").is_file());
            assert!(log.contains("\"packets\":2"), "{log}");
        }
        if log.contains("daemon stopped") {
            assert!(project.ends_with("5550101"));
            assert!(!dir.join("track-1.wav").exists());
        }
    }
    assert_eq!(dtmf, 1);
    assert!(f.ends.lock().unwrap().iter().any(|r| r == "daemon stopped"));
}

#[tokio::test]
async fn registered_login_must_match_both_fields_if_no_line_number() {
    let (root, _, sw) = setup();
    let peer = Peer::start(&sw, root.path(), "5550100", false).await;
    let invite = |to: &str| {
        peer.request("INVITE", "login", "5550102", to).replacen(
            "sip:5550100@",
            "sip:desk-5550100@",
            1,
        )
    };
    peer.send(&invite("<sip:5550101@127.0.0.1>")).await;
    peer.expect("SIP/2.0 404").await;
    peer.send(&invite("<sip:desk-5550100@127.0.0.1>")).await;
    peer.expect("SIP/2.0 180").await;
    peer.shutdown().await;
    sw.drain().await;
}

#[tokio::test]
async fn blocked_media_saves_the_reason_in_both_directions() {
    let (root, f, sw) = setup();
    let peer = Peer::start(&sw, root.path(), "5550100", false).await;
    let blocked = peer.sdp().replace("127.0.0.1", "127.0.0.2");
    let request = peer.request("INVITE", "blocked", "5550102", &peer.dest());
    peer.send(&request.replace(&peer.sdp(), &blocked)).await;
    peer.expect("SIP/2.0 488").await;
    sw.drain().await;

    peer.dial().await;
    let invite = peer.expect("INVITE ").await;
    peer.send(&response(
        &invite,
        "200 OK",
        "Content-Type: application/sdp\r\n",
        &blocked,
    ))
    .await;
    peer.expect("ACK ").await;
    peer.expect("BYE ").await;
    peer.shutdown().await;
    sw.drain().await;
    let reason = "media address not allowed; see --media-network";
    assert_eq!(f.ends.lock().unwrap().as_slice(), [reason, reason]);
    for session in f.sessions.lock().unwrap().iter() {
        let calls = session
            .workspace_path
            .as_ref()
            .unwrap()
            .join(&session.session_id)
            .join("calls");
        let dir = std::fs::read_dir(calls)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let log = std::fs::read_to_string(dir.join("transcript.jsonl")).unwrap();
        assert!(log.contains(reason));
    }
}

#[tokio::test]
async fn outbound_proxy_auth_failed_dial_and_local_hangup() {
    let (root, f, sw) = setup();
    let a = Peer::start(&sw, root.path(), "5550100", false).await;
    let first = a.dial().await;
    let invite = a.expect("INVITE ").await;
    a.send(&response(&invite, "486 Busy Here", "", "")).await;
    a.expect("ACK ").await;
    sw.drain().await;
    assert_eq!(f.ends.lock().unwrap()[0], "busy");
    let other = a.dial().await;
    assert_ne!(first, other);
    let invite = a.expect("INVITE ").await;
    a.send(&response(
        &invite,
        "407 Proxy Authentication Required",
        "Proxy-Authenticate: Digest realm=\"local\", nonce=\"once\"\r\n",
        "",
    ))
    .await;
    a.expect("ACK ").await;
    let invite = a.expect("INVITE ").await;
    assert!(header(&invite, "Proxy-Authorization").contains("response="));
    a.send(&response(
        &invite,
        "200 OK",
        "Content-Type: application/sdp\r\n",
        &a.sdp(),
    ))
    .await;
    a.expect("ACK ").await;
    f.until(|| f.has("Opening hours")).await;
    assert!(sw.hangup());
    a.expect("BYE ").await;
    a.shutdown().await;
    sw.drain().await;
    assert_eq!(f.ends.lock().unwrap()[1], "local hangup");
}

#[tokio::test]
async fn cancel_while_models_load_and_hang_up_while_ringing() {
    let (root, f, sw) = setup();
    f.blocked.store(true, Ordering::SeqCst);
    let a = Peer::start(&sw, root.path(), "5550100", false).await;
    a.invite("early").await;
    a.send(&a.request("CANCEL", "early", "5550102", &a.dest()))
        .await;
    a.expect("SIP/2.0 200").await;
    a.expect("SIP/2.0 487").await;
    sw.drain().await;
    a.dial().await;
    let invitation = a.expect("INVITE ").await;
    assert!(sw.hangup());
    a.expect("CANCEL ").await;
    a.send(&response(
        &invitation,
        "200 OK",
        "Content-Type: application/sdp\r\n",
        &a.sdp(),
    ))
    .await;
    a.expect("ACK ").await;
    a.expect("BYE ").await;
    a.shutdown().await;
    sw.drain().await;
    assert_eq!(f.ends.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn goodbye_finishes_before_bye_without_a_model_request() {
    let (root, f, sw) = setup();
    f.goodbye.store(true, Ordering::SeqCst);
    let a = Peer::start(&sw, root.path(), "5550100", false).await;
    a.answer("goodbye").await;
    f.until(|| f.has("AI assistant")).await;
    let mut buf = [0; 512];
    let (_, dst) = a.rtp.recv_from(&mut buf).await.unwrap();
    let mut audio = [0u8; 172];
    audio[0] = 128;
    a.rtp.send_to(&audio, dst).await.unwrap();
    a.expect("BYE ").await;
    a.shutdown().await;
    sw.drain().await;
    assert!(f.has("Thank you. Goodbye."));
    assert_eq!(f.turns.load(Ordering::SeqCst), 0);
    assert_eq!(f.ends.lock().unwrap()[0], "goodbye");
}

#[tokio::test]
async fn either_party_can_hang_up_with_tts_and_model_pending() {
    for local in [true, false] {
        let (root, f, sw) = setup();
        let a = Peer::start(&sw, root.path(), "5550100", true).await;
        let to = a.answer("pending").await;
        f.until(|| f.has("AI assistant")).await;
        let mut buf = [0; 512];
        let (_, dst) = timeout(Duration::from_secs(1), a.rtp.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let mut audio = [0u8; 172];
        audio[0] = 128;
        a.rtp.send_to(&audio, dst).await.unwrap();
        f.until(|| f.has("Played!")).await;
        let reason = if local {
            assert!(sw.hangup());
            a.expect("BYE ").await;
            "local hangup"
        } else {
            a.send(&a.request("BYE", "pending", "5550102", &to)).await;
            a.expect("SIP/2.0 200").await;
            "remote hangup"
        };
        f.until(|| f.cancel.load(Ordering::SeqCst)).await;
        timeout(Duration::from_secs(1), f.model_cancelled.cancelled())
            .await
            .unwrap();
        a.shutdown().await;
        sw.drain().await;
        assert_eq!(*f.ends.lock().unwrap(), [reason]);
        assert!(!f.has("Unheard"));
        let dir = std::fs::read_dir(root.path().join("5550100/0/calls"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        for name in ["track-1.wav", "track-2.wav"] {
            let mut track = hound::WavReader::open(dir.join(name)).unwrap();
            assert_eq!(track.spec().sample_rate, 16000);
            assert_eq!(track.spec().channels, 1);
            assert!(track
                .samples::<i16>()
                .any(|s| s.unwrap().unsigned_abs() > 1000));
        }
    }
}

#[tokio::test]
async fn maximum_duration_ends_with_farewell() {
    let (root, f, sw) = setup();
    let a = Peer::start_with_limit(&sw, root.path(), "5550100", false, 1).await;
    a.answer("duration").await;
    a.expect("BYE ").await;
    a.shutdown().await;
    sw.drain().await;
    assert!(f.has("AI assistant") && f.has("Goodbye."));
    assert_eq!(f.ends.lock().unwrap()[0], "duration limit");
}

#[tokio::test]
async fn local_rejection_and_remote_bye_during_warmup() {
    let (root, f, sw) = setup();
    f.blocked.store(true, Ordering::SeqCst);
    let a = Peer::start(&sw, root.path(), "5550100", false).await;
    a.invite("reject").await;
    assert!(sw.hangup());
    a.expect("SIP/2.0 480").await;
    sw.drain().await;
    a.dial().await;
    let invitation = a.expect("INVITE ").await;
    a.send(&response(
        &invitation,
        "200 OK",
        "Content-Type: application/sdp\r\n",
        &a.sdp(),
    ))
    .await;
    let ack = a.expect("ACK ").await;
    let bye = format!("BYE sip:5550100@127.0.0.1 SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1;branch=z9hG4bKdone\r\nTo: {}\r\nFrom: {}\r\nCall-ID: {}\r\nCSeq: 2 BYE\r\nContent-Length: 0\r\n\r\n",header(&ack,"From"),header(&ack,"To"),header(&ack,"Call-ID"));
    a.send(&bye).await;
    a.expect("SIP/2.0 200").await;
    a.shutdown().await;
    sw.drain().await;
    assert_eq!(*f.ends.lock().unwrap(), ["local hangup", "remote hangup"]);
    assert!(f.history.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_task_call_follows_its_brief_and_ends_itself() {
    let (root, f, sw) = setup();
    let a = Peer::start(&sw, root.path(), "5550100", false).await;
    let call = a.place("Ask the price of the blue table", Some("zh")).await;
    let transcript = call.directory.join("transcript.jsonl");
    assert!(transcript.is_file() && !call.ended.is_cancelled());
    let invitation = a.expect("INVITE ").await;
    a.send(&response(
        &invitation,
        "200 OK",
        "Content-Type: application/sdp\r\n",
        &a.sdp(),
    ))
    .await;
    a.expect("ACK ").await;
    f.until(|| f.has("人工智能")).await;
    let mut buf = [0; 512];
    let (_, dst) = a.rtp.recv_from(&mut buf).await.unwrap();
    f.until(|| f.has("Opening hours")).await;
    let mut audio = [0u8; 172];
    audio[0] = 128;
    a.rtp.send_to(&audio, dst).await.unwrap();
    a.expect("BYE ").await;
    timeout(Duration::from_secs(5), call.ended.cancelled())
        .await
        .unwrap();
    assert_eq!(*f.ends.lock().unwrap(), ["completed"]);
    let log = std::fs::read_to_string(transcript).unwrap();
    assert!(log.contains("answered") && log.contains("completed"));
    // The brief is for the model, never for the other person.
    assert!(!f.has("blue table"));

    // Whoever placed the call can end it while it rings.
    let call = a.place("Ask the price of the blue table", None).await;
    a.expect("INVITE ").await;
    call.hangup.cancel();
    a.expect("CANCEL ").await;
    a.shutdown().await;
    sw.drain().await;
    assert!(call.ended.is_cancelled());
}
