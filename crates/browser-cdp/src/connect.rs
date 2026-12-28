//! Attaching to a browser that someone else started, on this machine or on a
//! remote Windows or Linux host, through its CDP endpoint.
//!
//! The endpoint comes only from the host's configuration. A script can list
//! the endpoint's pages and pick one by target ID, but it can never name an
//! address. CDP has no authentication of its own, so an endpoint that is not
//! on the loopback interface is refused unless the host explicitly allows
//! remote endpoints; the recommended setup is an SSH tunnel to a local port.
//! Discovery is one plain HTTP GET of `/json/version` with no proxy and no
//! redirects, and the WebSocket it names must be on the same host and port.

use anyhow::{bail, ensure, Context, Result};
use std::net::IpAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Host configuration: the CDP endpoint to attach to instead of launching Chrome.
pub const ENDPOINT_ENV: &str = "DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT";
/// Host configuration: `1` allows an endpoint that is not on the loopback interface.
pub const ALLOW_REMOTE_ENV: &str = "DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE";

/// Which page of an attached browser this host controls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetChoice {
    /// A new tab this host opens, and closes again on close.
    NewTab,
    /// An existing page, chosen by target ID. Close only detaches.
    Existing(String),
}

/// A validated CDP endpoint from the host's configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    scheme: Scheme,
    host: String,
    port: u16,
    /// For a `ws://` endpoint: the path (and query) as configured.
    path: String,
    pub remote: bool,
    /// `https://` or `wss://`: discovery and the WebSocket use TLS, with the
    /// server's certificate checked against the public web roots.
    tls: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scheme {
    Http,
    Ws,
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

impl Endpoint {
    /// Parses and checks a configured endpoint: `http://host:port` (discovery)
    /// or `ws://host:port/devtools/browser/<id>`.
    pub fn parse(text: &str, allow_remote: bool) -> Result<Self> {
        let url = url::Url::parse(text.trim()).context("Invalid CDP endpoint")?;
        let (scheme, tls) = match url.scheme() {
            "http" => (Scheme::Http, false),
            "ws" => (Scheme::Ws, false),
            "https" => (Scheme::Http, true),
            "wss" => (Scheme::Ws, true),
            other => bail!("Unsupported CDP endpoint scheme {other}:"),
        };
        ensure!(
            url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
            "The CDP endpoint must not contain user info or a fragment"
        );
        let host = url
            .host_str()
            .context("The CDP endpoint needs a host")?
            .to_owned();
        let port = if tls { url.port_or_known_default() } else { url.port() }
            .context("The CDP endpoint needs an explicit port")?;
        let remote = !is_loopback(&host);
        ensure!(
            !remote || allow_remote,
            "The CDP endpoint is not on this machine. CDP has no authentication, so remote endpoints need the host setting {ALLOW_REMOTE_ENV}=1; an SSH tunnel to a local port is safer"
        );
        let path = match scheme {
            Scheme::Http => {
                ensure!(
                    matches!(url.path(), "" | "/") && url.query().is_none(),
                    "An http:// CDP endpoint is only host and port"
                );
                String::new()
            }
            Scheme::Ws => {
                ensure!(
                    url.path().starts_with("/devtools/browser/"),
                    "A ws:// CDP endpoint must be a browser target (/devtools/browser/…)"
                );
                match url.query() {
                    Some(query) => format!("{}?{query}", url.path()),
                    None => url.path().to_owned(),
                }
            }
        };
        Ok(Self {
            scheme,
            host,
            port,
            path,
            remote,
            tls,
        })
    }

    /// From the host's environment, if an endpoint is configured.
    pub fn from_env() -> Result<Option<Self>> {
        match std::env::var(ENDPOINT_ENV) {
            Ok(text) if !text.trim().is_empty() => {
                let allow = std::env::var(ALLOW_REMOTE_ENV).is_ok_and(|v| v == "1");
                Self::parse(&text, allow).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn authority(&self) -> String {
        if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// A short description without path or query, which can hold a token.
    pub fn display(&self) -> String {
        let scheme = match (self.scheme, self.tls) {
            (Scheme::Http, false) => "http",
            (Scheme::Http, true) => "https",
            (Scheme::Ws, false) => "ws",
            (Scheme::Ws, true) => "wss",
        };
        format!("{scheme}://{}", self.authority())
    }

    /// The browser's WebSocket address, discovering it for http:// endpoints.
    pub async fn websocket(&self, timeout: Duration) -> Result<String> {
        if self.scheme == Scheme::Ws {
            return Ok(format!("{}://{}{}", self.ws_scheme(), self.authority(), self.path));
        }
        let body = tokio::time::timeout(timeout, self.get("/json/version"))
            .await
            .context("The CDP endpoint did not answer in time")??;
        let version: serde_json::Value =
            serde_json::from_slice(&body).context("The CDP endpoint did not return JSON")?;
        let named = version["webSocketDebuggerUrl"]
            .as_str()
            .context("The CDP endpoint names no browser WebSocket")?;
        self.accept_websocket(named)
    }

    /// The browser's pages and webviews from `/json/list`, without attaching
    /// to any of them or opening a tab. URLs are redacted.
    pub async fn pages(&self, timeout: Duration) -> Result<serde_json::Value> {
        let body = tokio::time::timeout(timeout, self.get("/json/list"))
            .await
            .context("The CDP endpoint did not answer in time")??;
        let list: Vec<serde_json::Value> =
            serde_json::from_slice(&body).context("The CDP endpoint did not return a JSON list")?;
        Ok(list
            .into_iter()
            .filter(|t| matches!(t["type"].as_str(), Some("page" | "webview")))
            .map(|t| {
                serde_json::json!({
                    "targetId": t["id"],
                    "type": t["type"],
                    "title": t["title"],
                    "url": crate::page::redact_url(t["url"].as_str().unwrap_or_default()),
                })
            })
            .collect())
    }

    /// The discovered address must point back at this endpoint. Browsers name
    /// themselves `localhost` or `127.0.0.1`, which means the endpoint's own host.
    fn accept_websocket(&self, named: &str) -> Result<String> {
        let url =
            url::Url::parse(named).context("Invalid WebSocket address from the CDP endpoint")?;
        ensure!(
            (url.scheme() == "ws" || (self.tls && url.scheme() == "wss"))
                && url.path().starts_with("/devtools/browser/"),
            "The CDP endpoint named an unexpected WebSocket"
        );
        let host = url.host_str().unwrap_or_default();
        let port = url.port_or_known_default().unwrap_or(0);
        ensure!(
            (is_loopback(host)
                || host.trim_matches(['[', ']']) == self.host.trim_matches(['[', ']']))
                && (port == self.port || is_loopback(host) || self.tls),
            "The CDP endpoint pointed to a different host; refusing to follow it"
        );
        Ok(format!("{}://{}{}", self.ws_scheme(), self.authority(), url.path()))
    }

    fn ws_scheme(&self) -> &'static str {
        if self.tls {
            "wss"
        } else {
            "ws"
        }
    }

    /// One HTTP/1.1 GET without proxy, redirects or keep-alive; 64 KiB at most.
    async fn get(&self, path: &str) -> Result<Vec<u8>> {
        let host = self.host.trim_matches(['[', ']']);
        let tcp = tokio::net::TcpStream::connect((host, self.port))
            .await
            .context("Cannot reach the CDP endpoint")?;
        if !self.tls {
            return self.exchange(tcp, path).await;
        }
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
        let name = rustls::pki_types::ServerName::try_from(host.to_owned())
            .context("The CDP endpoint's host is not a valid TLS name")?;
        let stream = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config))
            .connect(name, tcp)
            .await
            .context("TLS with the CDP endpoint failed (its certificate must be valid for the host)")?;
        self.exchange(stream, path).await
    }

    async fn exchange<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
        &self,
        mut stream: S,
        path: &str,
    ) -> Result<Vec<u8>> {
        const LIMIT: usize = 64 * 1024;
        let request = format!("GET {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\nConnection: close\r\n\r\n", self.authority());
        stream.write_all(request.as_bytes()).await?;
        let mut reply = Vec::new();
        let mut chunk = [0u8; 4096];
        let (split, length) = loop {
            let read = stream.read(&mut chunk).await?;
            ensure!(read > 0, "The CDP endpoint closed the connection early");
            reply.extend_from_slice(&chunk[..read]);
            ensure!(
                reply.len() <= LIMIT,
                "The CDP endpoint's answer is too large"
            );
            if let Some(split) = reply.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&reply[..split]).to_ascii_lowercase();
                let status = head
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                ensure!(
                    status == "200",
                    "The CDP endpoint answered HTTP {status}; redirects are not followed"
                );
                ensure!(
                    !head.contains("transfer-encoding: chunked"),
                    "Chunked answers are not supported"
                );
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>())
                    })
                    .context("The CDP endpoint's answer has no length")??;
                ensure!(length <= LIMIT, "The CDP endpoint's answer is too large");
                break (split + 4, length);
            }
        };
        while reply.len() < split + length {
            let read = stream.read(&mut chunk).await?;
            ensure!(read > 0, "The CDP endpoint closed the connection early");
            reply.extend_from_slice(&chunk[..read]);
            ensure!(
                reply.len() <= LIMIT + split,
                "The CDP endpoint's answer is too large"
            );
        }
        Ok(reply[split..split + length].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_endpoints_are_accepted_and_remote_ones_need_the_host_switch() {
        let local = Endpoint::parse("http://127.0.0.1:9222", false).unwrap();
        assert!(!local.remote);
        assert_eq!(local.display(), "http://127.0.0.1:9222");
        assert!(Endpoint::parse("http://localhost:9222/", false).is_ok());
        assert!(Endpoint::parse("ws://[::1]:9222/devtools/browser/ab-12", false).is_ok());
        let error = Endpoint::parse("http://192.168.1.20:9222", false)
            .unwrap_err()
            .to_string();
        assert!(error.contains(ALLOW_REMOTE_ENV), "{error}");
        let remote = Endpoint::parse("http://192.168.1.20:9222", true).unwrap();
        assert!(remote.remote);
        let tls = Endpoint::parse("https://cdp.example.test", true).unwrap();
        assert_eq!(tls.display(), "https://cdp.example.test:443");
        assert_eq!(
            tls.accept_websocket("ws://localhost:9222/devtools/browser/x").unwrap(),
            "wss://cdp.example.test:443/devtools/browser/x"
        );
        assert!(Endpoint::parse("wss://127.0.0.1:9222/devtools/browser/x", false).is_ok());
        for bad in [
            "https://user:pw@127.0.0.1:9222",
            "wss://127.0.0.1:9222/devtools/page/x",
            "file:///tmp/x",
            "http://user:pw@127.0.0.1:9222",
            "http://127.0.0.1",
            "http://127.0.0.1:9222/json/version",
            "ws://127.0.0.1:9222/devtools/page/x",
        ] {
            assert!(Endpoint::parse(bad, true).is_err(), "{bad}");
        }
    }

    #[test]
    fn ws_endpoints_keep_their_path_but_display_hides_it() {
        let endpoint =
            Endpoint::parse("ws://10.0.0.5:9222/devtools/browser/abc?token=secret", true).unwrap();
        assert_eq!(endpoint.display(), "ws://10.0.0.5:9222");
        let ws = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(endpoint.websocket(Duration::from_secs(1)))
            .unwrap();
        assert_eq!(ws, "ws://10.0.0.5:9222/devtools/browser/abc?token=secret");
    }

    #[test]
    fn discovered_websockets_must_point_back_at_the_endpoint() {
        let endpoint = Endpoint::parse("http://10.0.0.5:9222", true).unwrap();
        assert_eq!(
            endpoint
                .accept_websocket("ws://127.0.0.1:9222/devtools/browser/x1")
                .unwrap(),
            "ws://10.0.0.5:9222/devtools/browser/x1"
        );
        assert_eq!(
            endpoint
                .accept_websocket("ws://10.0.0.5:9222/devtools/browser/x1")
                .unwrap(),
            "ws://10.0.0.5:9222/devtools/browser/x1"
        );
        assert!(endpoint
            .accept_websocket("ws://evil.test:9222/devtools/browser/x1")
            .is_err());
        assert!(endpoint
            .accept_websocket("ws://10.0.0.6:9222/devtools/browser/x1")
            .is_err());
        assert!(endpoint
            .accept_websocket("wss://10.0.0.5:9222/devtools/browser/x1")
            .is_err());
        assert!(endpoint
            .accept_websocket("ws://10.0.0.5:9222/devtools/page/x1")
            .is_err());
    }
}
