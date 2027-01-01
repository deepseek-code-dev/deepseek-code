use super::*;
use std::io;
use tokio::time::{timeout_at, Duration, Instant};

pub(super) const PROTOCOL_VERSION: u64 = 1;
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("cannot connect to CUA helper: {0}")]
    Connect(io::Error),
    #[error("CUA helper probe timeout")]
    Timeout,
    #[error("CUA helper disconnected: {0}")]
    Disconnected(#[from] io::Error),
    #[error("malformed CUA helper response: {0}")]
    Malformed(&'static str),
    #[error("unsupported CUA helper protocol {0} (expected {PROTOCOL_VERSION})")]
    UnsupportedProtocol(u64),
    #[error("CUA helper identity does not match the requested socket")]
    IdentityMismatch,
    #[error("CUA helper PID changed during diagnostics")]
    PidChanged,
    #[error(transparent)]
    Remote(CuaError),
}

impl ProbeError {
    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Connect(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused))
    }

    pub fn reason(&self) -> &'static str {
        match self {
            Self::Connect(e) => match e.kind() {
                io::ErrorKind::NotFound => "not_found",
                io::ErrorKind::ConnectionRefused => "connection_refused",
                _ => "connect_failed",
            },
            Self::Timeout => "timeout",
            Self::Disconnected(_) => "disconnected",
            Self::Malformed(_) => "malformed_response",
            Self::UnsupportedProtocol(_) => "unsupported_protocol",
            Self::IdentityMismatch => "identity_mismatch",
            Self::PidChanged => "pid_changed",
            Self::Remote(_) => "helper_error",
        }
    }
}

impl From<ProbeError> for CuaError {
    fn from(err: ProbeError) -> Self {
        match err {
            ProbeError::Remote(err) => err,
            ProbeError::UnsupportedProtocol(_) => Self::Unsupported(err.to_string()),
            _ => Self::Platform(err.to_string()),
        }
    }
}

#[derive(Debug)]
pub struct HelperInfo {
    pub legacy: bool,
    pub element_query: bool,
    pub global_control: bool,
    /// Page locators, `open_url` and `activate_window`.
    pub browser_pages: bool,
    pub diagnostics: Option<Value>,
}

/// Keep a valid liveness response even if negotiation or diagnostics failed.
pub struct HelperProbe {
    pub ping: Option<Value>,
    pub result: Result<HelperInfo, ProbeError>,
}

pub(super) struct Connection {
    pub(super) stream: BufReader<UnixStream>,
    ping: Value,
    deadline: Instant,
}

fn valid_pid(pid: &Value) -> bool {
    pid.as_u64().is_some_and(|n| n > 0 && n <= u32::MAX as u64)
}

impl Connection {
    pub(super) async fn open(path: &Path) -> Result<Self, ProbeError> {
        let deadline = Instant::now() + PROBE_TIMEOUT;
        timeout_at(deadline, async {
            let socket = UnixStream::connect(path)
                .await
                .map_err(ProbeError::Connect)?;
            let mut stream = BufReader::new(socket);
            let request = IpcRequest {
                method: "ping".into(),
                tool: None,
                args: json!({}),
            };
            let ping = send_request(&mut stream, request).await?.value;
            if ping["alive"] != true
                || !valid_pid(&ping["pid"])
                || !ping["platform"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
                || !ping["socket"].is_string()
            {
                return Err(ProbeError::Malformed("invalid ping"));
            }
            if ping["socket"] != path.to_string_lossy().as_ref() {
                return Err(ProbeError::IdentityMismatch);
            }
            Ok(Self {
                stream,
                ping,
                deadline,
            })
        })
        .await
        .map_err(|_| ProbeError::Timeout)?
    }

    // Only an unversioned ping uses the old diagnostics flag for element_query.
    fn advertised_query(&self) -> Result<Option<bool>, ProbeError> {
        let Some(version) = self.ping.get("protocol_version") else {
            if self.ping.get("capabilities").is_some() || self.ping.get("helper_version").is_some()
            {
                return Err(ProbeError::Malformed("missing protocol_version"));
            }
            return Ok(None);
        };
        let version = version
            .as_u64()
            .ok_or(ProbeError::Malformed("protocol_version"))?;
        if version != PROTOCOL_VERSION {
            return Err(ProbeError::UnsupportedProtocol(version));
        }
        if !self.ping["helper_version"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        {
            return Err(ProbeError::Malformed("helper_version"));
        }
        let capabilities = self.ping["capabilities"]
            .as_array()
            .filter(|caps| caps.iter().all(Value::is_string))
            .ok_or(ProbeError::Malformed("capabilities"))?;
        Ok(Some(capabilities.iter().any(|cap| cap == "element_query")))
    }

    fn offers(&self, name: &str) -> bool {
        self.ping["capabilities"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|cap| cap == name))
    }

    pub(super) async fn negotiate(&mut self, diagnostics: bool) -> Result<HelperInfo, ProbeError> {
        let advertised = self.advertised_query()?;
        let mut info = HelperInfo {
            legacy: advertised.is_none(),
            element_query: advertised.unwrap_or(false),
            global_control: self.offers(crate::GLOBAL_CONTROL),
            browser_pages: self.offers("browser_pages"),
            diagnostics: None,
        };
        if diagnostics || info.legacy {
            let request = IpcRequest {
                method: "dispatch".into(),
                tool: Some("diagnostics".into()),
                args: json!({}),
            };
            let mut diag = timeout_at(self.deadline, send_request(&mut self.stream, request))
                .await
                .map_err(|_| ProbeError::Timeout)??
                .value;
            if !valid_pid(&diag["helper_pid"])
                || !diag["ready"].is_boolean()
                || diag
                    .get("supports_element_query")
                    .is_some_and(|v| !v.is_boolean())
                || diag.get("hints").is_some_and(|v| !v.is_array())
            {
                return Err(ProbeError::Malformed("invalid diagnostics"));
            }
            if diag["via_helper"] != true || diag["helper_socket"] != self.ping["socket"] {
                return Err(ProbeError::IdentityMismatch);
            }
            if diag["helper_pid"] != self.ping["pid"] {
                return Err(ProbeError::PidChanged);
            }
            if info.legacy {
                info.element_query = diag["supports_element_query"] == true;
            }
            if !info.element_query {
                note_legacy_helper(&mut diag);
            }
            info.diagnostics = Some(diag);
        }
        Ok(info)
    }
}

/// Backward-compatible, bounded liveness check. Use probe_helper for management.
pub async fn ping_helper(path: &Path) -> Option<Value> {
    let connection = Connection::open(path).await.ok()?;
    connection.advertised_query().ok()?;
    Some(connection.ping)
}

// An old open connection can still reply after a replacement binds the same path.
fn socket_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

/// Probe this exact socket, never the caller's local backend. Only a read-only
/// management probe can be repeated, once, if the helper changed mid-probe.
pub async fn probe_helper(path: &Path) -> HelperProbe {
    probe_inner(path, |_| {}).await
}

/// Return the kernel peer PID of the connection that supplied the final probe.
/// A missing PID cannot establish ownership of an answering macOS Helper.
#[cfg(target_os = "macos")]
pub async fn probe_helper_with_peer_pid(path: &Path) -> (HelperProbe, Option<u32>) {
    let mut pid = None;
    let probe = probe_inner(path, |stream| {
        pid = stream
            .peer_cred()
            .ok()
            .and_then(|cred| cred.pid()?.try_into().ok());
    })
    .await;
    (probe, pid)
}

async fn probe_inner(path: &Path, inspect: impl FnOnce(&UnixStream)) -> HelperProbe {
    let mut retry = true;
    loop {
        let socket = socket_identity(path);
        let mut connection = match Connection::open(path).await {
            Ok(connection) => connection,
            Err(err) => {
                // The old listener may close before replying to ping. EOF alone
                // is not evidence of a replacement; require two distinct sockets.
                if retry
                    && socket
                        .zip(socket_identity(path))
                        .is_some_and(|(before, after)| before != after)
                {
                    retry = false;
                    continue;
                }
                return HelperProbe {
                    ping: None,
                    result: Err(err),
                };
            }
        };
        let mut result = connection.negotiate(true).await;
        let replaced = socket.is_some() && socket_identity(path) != socket;
        if retry && (replaced || matches!(result, Err(ProbeError::PidChanged))) {
            retry = false;
            continue;
        }
        if replaced {
            result = Err(ProbeError::IdentityMismatch);
        }
        inspect(connection.stream.get_ref());
        return HelperProbe {
            ping: Some(connection.ping),
            result,
        };
    }
}
