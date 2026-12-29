//! Attaching to a browser that this host did not start, through a CDP
//! endpoint on another network address (a stand-in for a remote Linux host:
//! same machine, non-loopback interface). Chrome 156 binds its debugging port
//! to loopback only and ignores `--remote-debugging-address`, so, as on a real
//! remote host, a port forwarder (here a small TCP relay; there an SSH tunnel
//! or similar) exposes it. Ignored by default; needs Chrome.

mod support;

use browser_cdp::{ControlledPage, Endpoint, PageSource, TargetChoice};
use serde_json::json;
use std::time::Duration;

const BUDGET: Duration = Duration::from_secs(30);

/// The machine's own non-loopback address (no packet is sent).
fn lan_address() -> String {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("203.0.113.1:9").unwrap();
    socket.local_addr().unwrap().ip().to_string()
}

/// A browser someone else runs: headless, listening on all interfaces, with
/// one page of its own open.
struct Remote {
    child: std::process::Child,
    port: u16,
    _profile: tempfile::TempDir,
}

/// Relays a port on the non-loopback address to Chrome's loopback port.
fn forward(to: u16) -> u16 {
    let listener = std::net::TcpListener::bind((lan_address().as_str(), 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for inbound in listener.incoming().flatten() {
            let Ok(outbound) = std::net::TcpStream::connect(("127.0.0.1", to)) else {
                continue;
            };
            let (mut a, mut b) = (inbound.try_clone().unwrap(), outbound.try_clone().unwrap());
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut a, &mut b);
            });
            let (mut a, mut b) = (outbound, inbound);
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut a, &mut b);
            });
        }
    });
    port
}

impl Remote {
    fn start(first_page: &str) -> Self {
        let profile = tempfile::tempdir().unwrap();
        let chrome = std::env::var("DEEPSEEK_CODE_BROWSER_CHROME")
            .expect("set DEEPSEEK_CODE_BROWSER_CHROME");
        let child = std::process::Command::new(chrome)
            .args([
                "--headless=new",
                "--remote-debugging-port=0",
                "--no-first-run",
            ])
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .arg(first_page)
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let file = profile.path().join("DevToolsActivePort");
        for _ in 0..200 {
            if let Some(port) = std::fs::read_to_string(&file)
                .ok()
                .and_then(|t| t.lines().next()?.parse().ok())
            {
                return Self {
                    child,
                    port: forward(port),
                    _profile: profile,
                };
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("remote Chrome did not start");
    }

    fn endpoint(&self) -> String {
        format!("http://{}:{}", lan_address(), self.port)
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The one page of the remote browser that this test did not open.
async fn theirs_id_again(endpoint: &Endpoint, dir: &std::path::Path) -> String {
    let mut probe = attach(endpoint, TargetChoice::NewTab, dir).await;
    let targets = probe.run("targets", &json!({}), BUDGET).await.unwrap();
    let id = targets
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["current"] == false)
        .and_then(|t| t["targetId"].as_str())
        .unwrap()
        .to_owned();
    probe.close().await;
    id
}

async fn attach(
    endpoint: &Endpoint,
    target: TargetChoice,
    dir: &std::path::Path,
) -> ControlledPage {
    ControlledPage::open(
        &PageSource::Attach {
            endpoint: endpoint.clone(),
            target,
            timeout: BUDGET,
        },
        dir.join("shots"),
    )
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "needs a real Chrome"]
async fn live_remote_endpoint_new_tab_and_existing_page() {
    let site = support::site::start();
    let mut remote = Remote::start(&site.url("/dialogs"));
    let dir = tempfile::tempdir().unwrap();
    let address = remote.endpoint();
    assert!(
        !address.contains("127.0.0.1"),
        "the endpoint must not be loopback: {address}"
    );
    // Without the host's explicit permission a non-loopback endpoint is refused.
    assert!(Endpoint::parse(&address, false).is_err());
    let endpoint = Endpoint::parse(&address, true).unwrap();
    assert!(endpoint.remote);

    // A new tab of our own: real input, then close only that tab.
    let mut tab = attach(&endpoint, TargetChoice::NewTab, dir.path()).await;
    assert!(!tab.owns_browser());
    tab.run("goto", &json!({"url": site.url("/form")}), BUDGET)
        .await
        .unwrap();
    tab.run(
        "fill",
        &json!({"selector": "#name", "value": "远程 \"tab\""}),
        BUDGET,
    )
    .await
    .unwrap();
    tab.run("click", &json!({"selector": "#submit"}), BUDGET)
        .await
        .unwrap();
    tab.run("waitFor", &json!({"selector": "#receipt"}), BUDGET)
        .await
        .unwrap();
    assert_eq!(site.count(), 1);
    let targets = tab.run("targets", &json!({}), BUDGET).await.unwrap();
    let pages = targets.as_array().unwrap();
    eprintln!("targets: {targets}");
    assert_eq!(pages.len(), 2, "the remote user's page and ours");
    let theirs = pages.iter().find(|p| p["current"] == false).unwrap();
    assert!(theirs["url"].as_str().unwrap().ends_with("/dialogs"));
    let their_id = theirs["targetId"].as_str().unwrap().to_owned();
    tab.close().await;

    // The remote browser and its own page are still there; our tab is gone.
    let mut existing = attach(
        &endpoint,
        TargetChoice::Existing(their_id.clone()),
        dir.path(),
    )
    .await;
    assert_eq!(
        existing.run("title", &json!({}), BUDGET).await.unwrap(),
        "dialogs"
    );
    let after = existing.run("targets", &json!({}), BUDGET).await.unwrap();
    assert_eq!(
        after.as_array().unwrap().len(),
        1,
        "our tab was closed: {after}"
    );
    // Dialogs of an attached page are still answered.
    existing
        .run("click", &json!({"selector": "#confirm"}), BUDGET)
        .await
        .unwrap();
    assert_eq!(
        existing.run("title", &json!({}), BUDGET).await.unwrap(),
        "false"
    );
    // Closing an attached page only detaches.
    existing.close().await;
    assert!(
        remote.child.try_wait().unwrap().is_none(),
        "the remote browser keeps running"
    );
    let mut again = attach(&endpoint, TargetChoice::Existing(their_id), dir.path()).await;
    assert_eq!(
        again.run("title", &json!({}), BUDGET).await.unwrap(),
        "false"
    );
    // Switching pages by target ID, and an unknown ID, are both explicit.
    let error = again
        .run("attach", &json!({"targetId": "0000"}), BUDGET)
        .await
        .unwrap_err();
    assert_eq!(error.reason(), "invalid_target");
    // The user's own tab cannot be closed by closeTab; detach leaves it open.
    let refused = again.close_tab().await.unwrap_err();
    assert_eq!(refused.reason(), "not_allowed");
    let status = again.run("status", &json!({}), BUDGET).await.unwrap();
    assert_eq!(status["tab"], "attached (not opened by this task)", "{status}");
    assert!(again.detach_page().await.is_ok());
    let still = attach(&endpoint, TargetChoice::Existing(theirs_id_again(&endpoint, dir.path()).await), dir.path()).await;
    assert_eq!(still.target_id().is_some(), true);
    still.close().await;
    // A tab this task opened there: closeTab closes it and ends this page.
    let mut mine = attach(&endpoint, TargetChoice::NewTab, dir.path()).await;
    assert!(!mine.close_tab().await.unwrap(), "the page ends with its tab");
    mine.close().await;
    assert!(remote.child.try_wait().unwrap().is_none(), "the remote browser keeps running");
    assert_eq!(site.count(), 1);
}

#[tokio::test]
#[ignore = "needs a real Chrome"]
async fn live_endpoint_that_points_elsewhere_is_refused() {
    // A fake endpoint that names a WebSocket on another host.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let body = r#"{"webSocketDebuggerUrl":"ws://evil.test:9222/devtools/browser/abc"}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}"), false).unwrap();
    let error = endpoint.websocket(BUDGET).await.unwrap_err().to_string();
    assert!(error.contains("different host"), "{error}");
}
