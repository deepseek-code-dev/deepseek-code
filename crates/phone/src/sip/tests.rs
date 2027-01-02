use super::*;
use tokio::net::UdpSocket;

fn old_line(port: u16) -> Line {
    serde_json::from_value(serde_json::json!({
        "number": "+12025550100", "project": std::env::current_dir().unwrap(),
        "server": "127.0.0.1", "port": port, "protocol": "udp",
        "username": "desk", "password": id(), "callers": [], "anyone": false,
        "outbound": true, "record": false, "language": "en", "notice": "",
        "max_seconds": 60, "silence_seconds": 15
    }))
    .unwrap()
}

#[test]
fn old_line_keeps_its_sharing_policy_and_public_opt_in_is_valid() {
    let mut line = old_line(5060);
    assert!(!line.share_project);
    for enabled in [true, false] {
        line.share_project = enabled;
        let stored = serde_json::to_value(&line).unwrap();
        assert_eq!(
            serde_json::from_value::<Line>(stored)
                .unwrap()
                .share_project,
            enabled
        );
    }
    line.share_project = true;
    line.outbound = false;
    assert!(line.validate().is_err());
    line.anyone = true;
    line.validate().unwrap();
    assert!(!line.web_search);
    line.web_search = true;
    assert!(line.validate().is_err());
}

#[test]
fn old_line_defaults_to_peer_only_and_saved_networks_are_rechecked() {
    let mut line = old_line(5060);
    line.validate().unwrap();
    assert!(line.media_networks.is_empty());
    line.media_networks = vec!["192.0.2.0/24".parse().unwrap()];
    let mut saved = serde_json::to_value(&line).unwrap();
    assert_eq!(saved["media_networks"][0], "192.0.2.0/24");
    saved["media_networks"][0] = "127.0.0.2/32".into();
    assert!(serde_json::from_value::<Line>(saved)
        .unwrap()
        .validate()
        .is_err());
}

async fn receive(peer: &UdpSocket) -> Packet {
    let mut buf = [0; 4096];
    let n = timeout(Duration::from_secs(2), peer.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    Packet::parse(&buf[..n]).unwrap()
}

async fn reply(
    peer: &UdpSocket,
    ep: &mut Endpoint,
    request: &Packet,
    status: &str,
    extra: &str,
    body: &str,
) -> Packet {
    let data = request.reply(status, "remote", extra, body);
    peer.send_to(data.as_bytes(), ep.wire.local).await.unwrap();
    timeout(Duration::from_secs(2), ep.wire.read())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn register_retries_interval_once_and_keeps_it_through_auth_and_refresh() -> Result<()> {
    for (header, interval) in [("Min-Expires: 900\r\n", "900"), ("", "600")] {
        let peer = UdpSocket::bind("127.0.0.1:0").await?;
        let mut ep = Endpoint::open(Arc::new(old_line(peer.local_addr()?.port()))).await?;
        let mut reg = Registration::new(&ep);
        reg.tick(&mut ep).await?;
        let first = receive(&peer).await;
        assert_eq!(first.get("Expires"), "180");
        assert_eq!(first.party("To").as_deref(), Some("desk"));
        assert!(first.get("Contact").starts_with("<sip:desk@"));
        let short = reply(&peer, &mut ep, &first, "423 Interval Too Brief", header, "").await;
        reg.response(&mut ep, &short).await?;
        let retry = receive(&peer).await;
        assert_eq!(retry.get("Expires"), interval);
        let challenge = reply(
            &peer,
            &mut ep,
            &retry,
            "401 Unauthorized",
            "WWW-Authenticate: Digest realm=\"local\", nonce=\"once\"\r\n",
            "",
        )
        .await;
        reg.response(&mut ep, &challenge).await?;
        let auth = receive(&peer).await;
        assert_eq!(auth.get("Expires"), interval);
        assert!(auth.get("Authorization").contains("username=\"desk\""));
        let ok = reply(&peer, &mut ep, &auth, "200 OK", "", "").await;
        let before = Instant::now();
        reg.response(&mut ep, &ok).await?;
        let half = Duration::from_secs(interval.parse::<u64>()? / 2);
        assert!(
            reg.registered
                && reg.deadline >= before + half
                && reg.deadline <= Instant::now() + half
        );
        reg.deadline = Instant::now();
        reg.tick(&mut ep).await?;
        let refresh = receive(&peer).await;
        assert_eq!(refresh.get("Expires"), interval);
        let again = reply(
            &peer,
            &mut ep,
            &refresh,
            "423 Interval Too Brief",
            "Min-Expires: 1200\r\n",
            "",
        )
        .await;
        assert!(reg.response(&mut ep, &again).await.is_err());
    }
    Ok(())
}

// Linux routes all of 127/8 to loopback without configuring interface aliases.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn call_uses_separate_loopback_media_and_credential_contact() -> Result<()> {
    let sip = UdpSocket::bind("127.0.0.1:0").await?;
    let rtp = UdpSocket::bind("127.0.0.2:0").await?;
    let mut line = old_line(sip.local_addr()?.port());
    // Only this private fixture constructs an endpoint without serve's validation.
    line.media_networks = vec!["127.0.0.2/32".parse()?];
    assert!(line.validate().is_err());
    let mut ep = Endpoint::open(Arc::new(line)).await?;
    let (connect, media) = oneshot::channel();
    let leg = Leg {
        ready: oneshot::channel().1,
        connect: Some(connect),
        stop: watch::channel(None).0,
        hangup: CancellationToken::new(),
    };
    let mut dialog = Dialog::outgoing(&mut ep, "+12025550102".into(), leg).await?;
    let invite = receive(&sip).await;
    assert_eq!(invite.target, "+12025550102");
    assert_eq!(invite.party("To").as_deref(), Some("+12025550102"));
    assert_eq!(invite.party("From").as_deref(), Some("+12025550100"));
    assert!(invite.get("Contact").starts_with("<sip:desk@"));
    assert!(invite.body.contains("RTP/AVP 0 8 101\r\n"));
    let sdp = Format::sdp(rtp.local_addr()?, None);
    let ok = reply(&sip, &mut ep, &invite, "200 OK", "", &sdp).await;
    assert!(dialog.packet(&mut ep, &ok).await?);
    assert_eq!(receive(&sip).await.method, Method::Ack);
    let mut media = media.await?;
    media.exchange(&[1000; crate::SAMPLES])?;
    let mut buf = [0; 256];
    let (len, dest) = timeout(Duration::from_secs(2), rtp.recv_from(&mut buf)).await??;
    assert_eq!(len, 12 + crate::SAMPLES);
    rtp.send_to(&buf[..len], dest).await?;
    for _ in 0..2 {
        media.exchange(&[0; crate::SAMPLES])?;
    }
    assert!(media.exchange(&[0; crate::SAMPLES])?.0[0] > 900);
    dialog.hangup(&mut ep, "local hangup").await?;
    assert_eq!(receive(&sip).await.method, Method::Bye);
    Ok(())
}
