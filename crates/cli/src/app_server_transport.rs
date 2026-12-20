//! Local-only WebSocket transport. One text message is one JSONL record.
use anyhow::{bail, ensure, Context, Result};
use futures::{SinkExt, StreamExt};
use ring::digest::{digest, SHA256};
use std::{future::Future, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_tungstenite::{
    accept_hdr_async_with_config, client_async_with_config,
    tungstenite::{
        client::IntoClientRequest,
        handshake::server::{ErrorResponse, Request, Response},
        http::{header, HeaderValue, StatusCode},
        protocol::WebSocketConfig,
        Message,
    },
    WebSocketStream,
};

const HANDSHAKE: Duration = Duration::from_secs(10);
// Match HAPI's gateway limit, including large thread/resume histories.
fn config() -> WebSocketConfig {
    WebSocketConfig {
        max_frame_size: Some(256 << 20),
        max_message_size: Some(256 << 20),
        ..Default::default()
    }
}

pub(crate) trait Socket: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Socket for T {}
type Stream = Box<dyn Socket>;
pub(crate) type WebSocket = WebSocketStream<Stream>;

enum Endpoint<'a> {
    Tcp(SocketAddr),
    Unix(&'a str),
}

fn parse(endpoint: &str) -> Result<Endpoint<'_>> {
    if let Some(path) = endpoint.strip_prefix("unix://") {
        ensure!(
            cfg!(unix) && path.starts_with('/') && !path.contains(['\0', '\r', '\n']),
            "Expected unix:///absolute/path on a Unix host"
        );
        return Ok(Endpoint::Unix(path));
    }
    let address: SocketAddr = endpoint
        .strip_prefix("ws://")
        .context("Expected unix:///absolute/path or ws://127.0.0.1:PORT")?
        .trim_end_matches('/')
        .parse()
        .context("Expected a loopback IP address and port")?;
    ensure!(
        address.ip().is_loopback() && address.port() != 0,
        "Expected a loopback IP address and nonzero port"
    );
    Ok(Endpoint::Tcp(address))
}

#[cfg(unix)]
mod unix {
    use anyhow::{ensure, Context, Result};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::Path,
    };
    use tokio::net::UnixListener;

    pub(super) struct Bound<'a> {
        pub listener: UnixListener,
        path: &'a Path,
        identity: (u64, u64),
    }

    impl<'a> Bound<'a> {
        pub fn bind(path: &'a str) -> Result<Self> {
            let path = Path::new(path);
            // chmod alone leaves a race between bind and chmod (and is not
            // enforced for socket access on every Unix). Never change umask.
            let dir = fs::symlink_metadata(path.parent().context("Missing socket directory")?)?;
            ensure!(
                dir.is_dir() && dir.uid() == unsafe { libc::geteuid() } && dir.mode() & 0o077 == 0,
                "Socket directory must be private (owned by you, mode 0700)"
            );
            let listener = UnixListener::bind(path).context("Cannot bind app-server socket")?;
            let meta = fs::symlink_metadata(path)?;
            let bound = Self {
                listener,
                path,
                identity: (meta.dev(), meta.ino()),
            };
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            Ok(bound)
        }
    }

    impl Drop for Bound<'_> {
        fn drop(&mut self) {
            if fs::symlink_metadata(self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.identity) {
                let _ = fs::remove_file(self.path);
            }
        }
    }
}

enum Listener<'a> {
    Tcp(TcpListener, &'a str),
    #[cfg(unix)]
    Unix(unix::Bound<'a>),
}

impl Listener<'_> {
    async fn accept(&self) -> Result<(Stream, Option<&str>)> {
        match self {
            Self::Tcp(listener, hash) => Ok((Box::new(listener.accept().await?.0), Some(hash))),
            #[cfg(unix)]
            Self::Unix(bound) => Ok((Box::new(bound.listener.accept().await?.0), None)),
        }
    }
}

fn authorized(request: &Request, expected: Option<&str>) -> bool {
    let headers = request.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    if headers.contains_key(header::ORIGIN)
        || headers.get_all(header::HOST).iter().count() != 1
        || !(host == "localhost"
            || host
                .parse::<SocketAddr>()
                .is_ok_and(|a| a.ip().is_loopback()))
        || request.uri().path_and_query().map(|p| p.as_str()) != Some("/")
    {
        return false;
    }
    let Some(expected) = expected else {
        return true;
    };
    if headers.get_all(header::AUTHORIZATION).iter().count() != 1 {
        return false;
    }
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| !s.trim().is_empty())
    else {
        return false;
    };
    let hash: String = digest(&SHA256, token.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    #[allow(deprecated)]
    ring::constant_time::verify_slices_are_equal(hash.as_bytes(), expected.as_bytes()).is_ok()
}

pub(crate) async fn listen<F, Fut>(endpoint: &str, hash: Option<&str>, serve: F) -> Result<()>
where
    F: Fn(DuplexStream, DuplexStream) -> Fut + Clone + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    let listener = match parse(endpoint)? {
        Endpoint::Tcp(addr) => {
            let hash =
                hash.context("TCP requires --ws-auth capability-token --ws-token-sha256 HEX")?;
            ensure!(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "Expected a SHA-256 hex digest"
            );
            Listener::Tcp(TcpListener::bind(addr).await?, hash)
        }
        #[cfg(unix)]
        Endpoint::Unix(path) => {
            ensure!(hash.is_none(), "Token authentication is for TCP only");
            Listener::Unix(unix::Bound::bind(path)?)
        }
        #[cfg(not(unix))]
        Endpoint::Unix(_) => bail!("Unix sockets are unavailable"),
    };
    let stop = crate::signals::interrupted();
    tokio::pin!(stop);
    loop {
        let (stream, hash) = tokio::select! {
            _ = &mut stop => return Ok(()),
            accepted = listener.accept() => accepted?,
        };
        let expected = hash.map(str::to_ascii_lowercase);
        let serve = serve.clone();
        tokio::spawn(async move {
            let check = move |request: &Request, response: Response| {
                if authorized(request, expected.as_deref()) {
                    Ok(response)
                } else {
                    let mut error = ErrorResponse::new(None);
                    *error.status_mut() = StatusCode::FORBIDDEN;
                    Err(error)
                }
            };
            let handshake = accept_hdr_async_with_config(stream, check, Some(config()));
            let Ok(Ok(socket)) = timeout(HANDSHAKE, handshake).await else {
                return;
            };
            let (input, writer) = tokio::io::duplex(64 * 1024);
            let (reader, output) = tokio::io::duplex(64 * 1024);
            // On either WS half closing, drop both bridge ends. The server
            // observes EOF and gets to finish its own disconnect processing.
            let (_, result) = tokio::join!(bridge(socket, writer, reader), serve(input, output));
            if let Err(error) = result {
                tracing::debug!(%error, "app-server connection ended");
            }
        });
    }
}

async fn bridge(socket: WebSocket, mut writer: DuplexStream, reader: DuplexStream) -> Result<()> {
    let (mut sink, mut source) = socket.split();
    let receive = async {
        while let Some(message) = source.next().await {
            match message? {
                Message::Text(text) => {
                    let text = text.trim();
                    ensure!(!text.contains(['\r', '\n']), "Expected one JSONL record");
                    writer.write_all(text.as_bytes()).await?;
                    writer.write_all(b"\n").await?;
                }
                Message::Close(_) => break,
                Message::Binary(_) => bail!("Expected WebSocket text"),
                _ => {}
            }
        }
        Ok(())
    };
    let send = async {
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await? {
            sink.send(Message::Text(line)).await?;
        }
        Ok(())
    };
    let result = tokio::select! { result = receive => result, result = send => result };
    // Reading a Close frame queues the peer's acknowledgement in tungstenite.
    let _ = timeout(Duration::from_secs(1), sink.close()).await;
    result
}

pub(crate) async fn connect(endpoint: &str, auth_env: Option<&str>) -> Result<WebSocket> {
    let mut request = "ws://localhost/".into_client_request()?;
    // Connect to the validated address directly; never follow a redirect with credentials.
    let stream: Stream = match parse(endpoint)? {
        Endpoint::Tcp(addr) => {
            let name = auth_env.context("TCP requires --remote-auth-token-env NAME")?;
            let token = std::env::var(name).context("Missing remote authentication token")?;
            ensure!(
                !token.trim().is_empty(),
                "Empty remote authentication token"
            );
            let mut value = HeaderValue::from_str(&format!("Bearer {token}"))?;
            value.set_sensitive(true);
            request.headers_mut().insert(header::AUTHORIZATION, value);
            Box::new(TcpStream::connect(addr).await?)
        }
        #[cfg(unix)]
        Endpoint::Unix(path) => {
            ensure!(auth_env.is_none(), "Token authentication is for TCP only");
            Box::new(tokio::net::UnixStream::connect(path).await?)
        }
        #[cfg(not(unix))]
        Endpoint::Unix(_) => bail!("Unix sockets are unavailable"),
    };
    Ok(timeout(
        HANDSHAKE,
        client_async_with_config(request, stream, Some(config())),
    )
    .await??
    .0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{Cli, Commands};

    #[test]
    fn hapi_launch_arguments_and_stdio() {
        let stdio =
            Cli::try_parse_with_mode_source(["dcl", "app-server", "-c", "key=value"]).unwrap();
        assert!(matches!(
            stdio.command,
            Some(Commands::AppServer { listen: None, .. })
        ));
        let tcp = [
            "dcl",
            "app-server",
            "--listen",
            "ws://127.0.0.1:8090",
            "--ws-auth",
            "capability-token",
            "--ws-token-sha256",
            "hash",
        ];
        assert!(Cli::try_parse_with_mode_source(tcp).is_ok());
        assert!(Cli::try_parse_with_mode_source(&tcp[..6]).is_err());
        let remote = Cli::try_parse_with_mode_source([
            "dcl",
            "--remote",
            tcp[3],
            "--remote-auth-token-env",
            "TOKEN",
            "resume",
            "saved",
        ])
        .unwrap();
        assert_eq!(remote.prompt.as_deref(), Some("resume"));
        assert_eq!(remote.remote_thread.as_deref(), Some("saved"));
        assert!(Cli::try_parse_with_mode_source(["dcl", "--remote", tcp[3], "resume"]).is_err());
        assert!(Cli::try_parse_with_mode_source(["dcl", "resume"])
            .unwrap()
            .remote
            .is_none());
    }

    #[test]
    fn loopback_bearer_and_origin_checks() {
        for invalid in [
            "ws://0.0.0.0:9000",
            "ws://127.0.0.1:9000?token=secret",
            "unix://relative",
            "wss://example.com",
        ] {
            assert!(parse(invalid).is_err());
        }
        assert!(parse("ws://[::1]:9000").is_ok());
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let mut request = "ws://localhost/".into_client_request().unwrap();
        assert!(authorized(&request, None));
        assert!(!authorized(&request, Some(hash)));
        request.headers_mut().insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer abc"),
        );
        assert!(authorized(&request, Some(hash)));
        assert!(!authorized(&request, Some(&"0".repeat(64))));
        request
            .headers_mut()
            .insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!authorized(&request, Some(hash)));
        assert!(!authorized(&request, None));
        request.headers_mut().remove(header::ORIGIN);
        request
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static("example.com"));
        assert!(!authorized(&request, None));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_socket_private_no_clobber_and_cleanup() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("test.sock");
        let path = path.to_str().unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o755))?;
        assert!(unix::Bound::bind(path).is_err());
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700))?;
        let bound = unix::Bound::bind(path)?;
        assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
        assert!(unix::Bound::bind(path).is_err());
        drop(bound);
        assert!(!std::path::Path::new(path).exists());
        let bound = unix::Bound::bind(path)?;
        fs::remove_file(path)?;
        fs::write(path, "replacement")?;
        drop(bound);
        assert_eq!(fs::read_to_string(path)?, "replacement");
        Ok(())
    }

    #[tokio::test]
    async fn websocket_jsonl_round_trip_and_disconnect_eof() -> Result<()> {
        use tokio_tungstenite::tungstenite::protocol::Role;
        let (a, b) = tokio::io::duplex(1024);
        let server = WebSocket::from_raw_socket(Box::new(a), Role::Server, None).await;
        let mut client = WebSocket::from_raw_socket(Box::new(b), Role::Client, None).await;
        let (input, writer) = tokio::io::duplex(64);
        let (reader, mut output) = tokio::io::duplex(64);
        let task = tokio::spawn(bridge(server, writer, reader));
        let mut lines = BufReader::new(input).lines();
        timeout(Duration::from_secs(3), async {
            client.send(Message::Text("{}".into())).await?;
            assert_eq!(lines.next_line().await?.as_deref(), Some("{}"));
            output.write_all(b"{\"id\":1}\n").await?;
            assert_eq!(client.next().await.unwrap()?.into_text()?, "{\"id\":1}");
            client.close(None).await?;
            assert!(lines.next_line().await?.is_none());
            task.await??;
            Ok(())
        })
        .await?
    }
}
