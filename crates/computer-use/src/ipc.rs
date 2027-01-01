//! Unix domain socket IPC for delegating Computer Use calls to a standalone
//! Aqua-session Helper App (`DeepSeek Computer Use.app`) on macOS (and Unix).
//!
//! When the Helper App is running and listening on `$DEEPSEEK_CODE_DATA_DIR/state/cua-helper.sock`
//! (or `DEEPSEEK_CODE_CUA_SOCKET`), any `dcl` process — including SSH sessions —
//! transparently forwards Computer Use tool calls over the local user-only (0600)
//! Unix socket so macOS TCC permissions stay anchored to the Helper App.

use crate::contract::{CuaError, CuaResult, ScreenshotPayload};
use crate::session::{CuaSession, ToolDispatchResult};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

mod probe;
#[cfg(target_os = "macos")]
mod secure;
#[cfg(target_os = "macos")]
pub use secure::{fill_secure_field, SecureTarget};
#[cfg(target_os = "macos")]
pub use probe::probe_helper_with_peer_pid;
pub use probe::{ping_helper, probe_helper, HelperInfo, HelperProbe, ProbeError};
use probe::{Connection, PROTOCOL_VERSION};

pub const SOCKET_ENV: &str = "DEEPSEEK_CODE_CUA_SOCKET";
pub const FORCE_LOCAL_ENV: &str = "DEEPSEEK_CODE_CUA_FORCE_LOCAL";

#[derive(Debug, Serialize, Deserialize)]
struct IpcRequest {
    method: String,
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Serialize, Deserialize)]
struct IpcScreenshot {
    width: u32,
    height: u32,
    mime_type: String,
    base64: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct IpcResponse {
    ok: bool,
    #[serde(default)]
    value: Value,
    #[serde(default)]
    screenshot: Option<IpcScreenshot>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_kind: Option<String>,
}

/// Resolves the default Unix socket path for the CUA Helper daemon.
pub fn default_socket_path() -> PathBuf {
    if let Ok(custom) = std::env::var(SOCKET_ENV) {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let data_dir = std::env::var("DEEPSEEK_CODE_DATA_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".deepseek-code"))
        })
        .unwrap_or_else(|| PathBuf::from("/tmp/.deepseek-code"));
    data_dir.join("state").join("cua-helper.sock")
}

/// Returns `true` when the local process should avoid delegating to the helper
/// (e.g. inside the helper server itself or when `DEEPSEEK_CODE_CUA_FORCE_LOCAL=1`).
pub fn is_force_local() -> bool {
    std::env::var(FORCE_LOCAL_ENV)
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
}

/// Only an absent/refused socket or explicit local mode allows local dispatch.
/// Once connected, even a failed handshake belongs to the helper path.
pub async fn try_dispatch_via_helper(
    socket_path: &Path,
    tool: &str,
    args: &Value,
) -> Option<CuaResult<ToolDispatchResult>> {
    if is_force_local() {
        return None;
    }
    let mut connection = match Connection::open(socket_path).await {
        Ok(connection) => connection,
        Err(err) if err.is_absent() => return None,
        Err(err) => return Some(Err(err.into())),
    };
    Some(dispatch(&mut connection, tool, args).await)
}

/// Request only a missing macOS permission on the same connection that proved
/// the managed Helper's identity. Never fall back locally or replay the request.
#[cfg(target_os = "macos")]
pub async fn request_helper_permission(
    path: &Path,
    pid: u32,
    kind: &str,
) -> Result<(), ProbeError> {
    let field = match kind {
        "accessibility" => "accessibility_trusted",
        "screen_recording" => "screen_recording_granted",
        _ => return Err(ProbeError::Malformed("permission kind")),
    };
    let mut connection = Connection::open(path).await?;
    let peer = connection.stream.get_ref().peer_cred()?;
    if peer.pid().map(|p| p as u32) != Some(pid) {
        return Err(ProbeError::IdentityMismatch);
    }
    let diag = connection.negotiate(true).await?.diagnostics.unwrap();
    if diag["helper_pid"] != pid {
        return Err(ProbeError::PidChanged);
    }
    if diag["screen_locked"] == false && diag[field] == false {
        let request = IpcRequest {
            method: "dispatch".into(),
            tool: Some("request_permission".into()),
            args: json!({"kind":kind}),
        };
        send_request(&mut connection.stream, request).await?;
    }
    Ok(())
}

async fn dispatch(
    connection: &mut Connection,
    tool: &str,
    args: &Value,
) -> CuaResult<ToolDispatchResult> {
    let diagnostics = matches!(tool, "diagnostics" | "check_permissions");
    let info = connection.negotiate(diagnostics).await?;
    if diagnostics {
        return Ok(ToolDispatchResult {
            value: info.diagnostics.expect("requested diagnostics"),
            screenshot: None,
        });
    }

    if tool == crate::GLOBAL_CONTROL && !info.global_control {
        return Err(CuaError::Unsupported(
            "the installed Computer Use helper is too old for full-screen capture and global input; run 'dcl cua helper install' in a terminal on the Mac to update it (add --signing-identity if it is signed with a certificate)".into(),
        ));
    }
    let pages = args["structured"] == true || matches!(tool, "open_url" | "activate_window");
    if pages && !info.browser_pages {
        return Err(CuaError::Unsupported(
            "the installed Computer Use helper is too old for page locators, goto and openBrowser; run 'dcl cua helper install' in a terminal on the Mac to update it (add --signing-identity if it is signed with a certificate)".into(),
        ));
    }
    let mut args = args.clone();
    if tool == "get_app_state" && !info.element_query && args["element_query"].is_string() {
        // findElements can still search a complete rendered AX tree.
        args.as_object_mut().unwrap().remove("element_query");
        args["disable_diffing"] = json!(true);
    }
    let screenshot_only = args["action_type"] == "Screenshot";
    let request = IpcRequest {
        method: "dispatch".to_string(),
        tool: Some(tool.to_string()),
        args,
    };
    // Never reconnect after writing a request, including when its reply was lost.
    let read_only = matches!(
        tool,
        "list_apps" | "list_windows" | "get_app_state" | "wait_for_settled_state"
    ) || (tool == crate::GLOBAL_CONTROL && screenshot_only);
    send_request(&mut connection.stream, request)
        .await
        .map_err(|err| {
            if !read_only && matches!(err, ProbeError::Disconnected(_) | ProbeError::Malformed(_)) {
                CuaError::UncertainDelivery(format!("{err}; observe state before retrying"))
            } else {
                err.into()
            }
        })
}

/// Sends a `reset` request to the helper if reachable.
pub async fn try_reset_via_helper(socket_path: &Path) -> bool {
    if is_force_local() {
        return false;
    }
    let Ok(mut connection) = Connection::open(socket_path).await else {
        return false;
    };
    if connection.negotiate(false).await.is_err() {
        return false;
    }
    send_request(
        &mut connection.stream,
        IpcRequest {
            method: "reset".to_string(),
            tool: None,
            args: json!({}),
        },
    )
    .await
    .is_ok()
}

async fn send_request(
    stream: &mut BufReader<UnixStream>,
    req: IpcRequest,
) -> Result<ToolDispatchResult, ProbeError> {
    let mut payload = serde_json::to_vec(&req).map_err(|_| ProbeError::Malformed("request"))?;
    payload.push(b'\n');
    stream.get_mut().write_all(&payload).await?;

    // Bound probe frames independently of desktop screenshots and AX snapshots.
    let probing = req.method == "ping" || req.tool.as_deref() == Some("diagnostics");
    let limit = if probing { 64 * 1024 } else { u64::MAX };
    let mut line = Vec::new();
    let n = (&mut *stream)
        .take(limit)
        .read_until(b'\n', &mut line)
        .await?;
    if n == 0 {
        return Err(ProbeError::Disconnected(
            std::io::ErrorKind::UnexpectedEof.into(),
        ));
    }
    if line.last() != Some(&b'\n') || !stream.buffer().is_empty() {
        return Err(ProbeError::Malformed(
            "expected one complete JSONL response",
        ));
    }

    let resp: IpcResponse = serde_json::from_slice(&line)
        .map_err(|_| ProbeError::Malformed("invalid JSON response"))?;
    if !resp.ok {
        let msg = resp
            .error
            .unwrap_or_else(|| "CUA helper returned an unspecified error".into());
        let error = error_from_kind(resp.error_kind.as_deref(), msg);
        return Err(ProbeError::Remote(error));
    }
    if resp.value.is_null()
        || resp.error.is_some()
        || resp.error_kind.is_some()
        || (probing && resp.screenshot.is_some())
    {
        return Err(ProbeError::Malformed("inconsistent response envelope"));
    }
    let screenshot = match resp.screenshot {
        Some(shot) => {
            let png_bytes = base64::engine::general_purpose::STANDARD
                .decode(shot.base64.trim())
                .map_err(|_| ProbeError::Malformed("invalid helper screenshot base64"))?;
            Some(ScreenshotPayload {
                png_bytes,
                width: shot.width,
                height: shot.height,
                mime_type: shot.mime_type,
            })
        }
        None => None,
    };

    Ok(ToolDispatchResult {
        value: resp.value,
        screenshot,
    })
}

// On macOS the helper is a separately installed copy of dcl. It can remain
// running across CLI upgrades, even when both report the same package version.
fn note_legacy_helper(report: &mut Value) {
    if report.get("hints").is_none() {
        report["hints"] = json!([]);
    }
    if let Some(hints) = report["hints"].as_array_mut() {
        hints.push(json!("Computer Use helper lacks element_query: enabled/actions may be missing and screenshots may invalidate indexes. Use getAXStateAndScreenshot() and refresh AX before acting."));
    }
}

fn error_kind(err: &CuaError) -> &'static str {
    match err {
        CuaError::PermissionDenied(_) => "permission_denied",
        CuaError::SafetyDenied(_) => "safety_denied",
        CuaError::InvalidArgument(_) => "invalid_argument",
        CuaError::NotFound(_) => "not_found",
        CuaError::StaleElement(_) => "stale_element",
        CuaError::Unsupported(_) => "unsupported",
        CuaError::VerificationFailed(_) => "verification_failed",
        CuaError::UncertainDelivery(_) => "uncertain_delivery",
        CuaError::Platform(_) => "platform",
    }
}

/// The message without its variant prefix: the kind travels separately and
/// the client rebuilds the same variant, whose display adds the prefix again.
fn error_detail(err: &CuaError) -> &str {
    match err {
        CuaError::PermissionDenied(detail)
        | CuaError::SafetyDenied(detail)
        | CuaError::InvalidArgument(detail)
        | CuaError::NotFound(detail)
        | CuaError::StaleElement(detail)
        | CuaError::Unsupported(detail)
        | CuaError::VerificationFailed(detail)
        | CuaError::UncertainDelivery(detail)
        | CuaError::Platform(detail) => detail,
    }
}

/// Rebuild the helper's error. A helper from an older build sends the full
/// display text, so its own prefix is dropped rather than shown twice.
fn error_from_kind(kind: Option<&str>, message: String) -> CuaError {
    let build: fn(String) -> CuaError = match kind {
        Some("permission_denied") => CuaError::PermissionDenied,
        Some("safety_denied") => CuaError::SafetyDenied,
        Some("invalid_argument") => CuaError::InvalidArgument,
        Some("not_found") => CuaError::NotFound,
        Some("stale_element") => CuaError::StaleElement,
        Some("unsupported") => CuaError::Unsupported,
        Some("verification_failed") => CuaError::VerificationFailed,
        Some("uncertain_delivery") => CuaError::UncertainDelivery,
        _ => CuaError::Platform,
    };
    let prefix = build(String::new()).to_string();
    match message.strip_prefix(prefix.as_str()) {
        Some(detail) => build(detail.to_owned()),
        None => build(message),
    }
}

/// Runs the Unix domain socket server until the process receives a termination signal.
pub async fn serve_unix_socket(socket_path: &Path, session: Arc<CuaSession>) -> CuaResult<()> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| CuaError::Platform(format!("failed to create socket dir: {e}")))?;
    }
    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }

    let listener = UnixListener::bind(socket_path)
        .map_err(|e| CuaError::Platform(format!("failed to bind {}: {e}", socket_path.display())))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600));
    }

    let socket_display = socket_path.display().to_string();
    loop {
        let (stream, _) = listener
            .accept()
            .await
            .map_err(|e| CuaError::Platform(format!("socket accept failed: {e}")))?;
        let sess = session.clone();
        let sock = socket_display.clone();
        tokio::spawn(async move {
            let _ = handle_connection(stream, sess, &sock).await;
        });
    }
}

async fn handle_connection(
    stream: UnixStream,
    session: Arc<CuaSession>,
    socket_display: &str,
) -> CuaResult<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    while reader
        .read_line(&mut line)
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
        > 0
    {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            line.clear();
            continue;
        }
        let resp = match serde_json::from_str::<IpcRequest>(trimmed) {
            #[cfg(target_os = "macos")]
            Ok(req) if req.method == secure::METHOD => {
                // Switch this connection to one bounded binary exchange. Never
                // let the password reach the JSON decoder or error renderer.
                if !reader.buffer().is_empty() {
                    return Err(CuaError::InvalidArgument("unexpected pipelined data".into()));
                }
                let socket = reader
                    .into_inner()
                    .reunite(write_half)
                    .map_err(|_| CuaError::Platform("invalid helper stream".into()))?;
                return secure::receive(socket, req.args).await;
            }
            Ok(req) => handle_request(&session, req, socket_display).await,
            Err(err) => IpcResponse {
                ok: false,
                value: Value::Null,
                screenshot: None,
                error: Some(format!("invalid JSON request: {err}")),
                error_kind: Some("invalid_argument".into()),
            },
        };
        let mut encoded = serde_json::to_string(&resp)
            .unwrap_or_else(|_| r#"{"ok":false,"error":"serialization failed"}"#.to_string());
        encoded.push('\n');
        write_half
            .write_all(encoded.as_bytes())
            .await
            .map_err(|e| CuaError::Platform(e.to_string()))?;
        write_half
            .flush()
            .await
            .map_err(|e| CuaError::Platform(e.to_string()))?;
        line.clear();
    }
    Ok(())
}

async fn handle_request(
    session: &CuaSession,
    req: IpcRequest,
    socket_display: &str,
) -> IpcResponse {
    match req.method.as_str() {
        "ping" => IpcResponse {
            ok: true,
            value: json!({
                "alive": true,
                "pid": std::process::id(),
                "platform": session.platform_name(),
                "socket": socket_display,
                "protocol_version": PROTOCOL_VERSION,
                "helper_version": env!("CARGO_PKG_VERSION"),
                "capabilities": ["element_query", crate::GLOBAL_CONTROL, "browser_pages"],
            }),
            screenshot: None,
            error: None,
            error_kind: None,
        },
        "reset" => {
            session.reset_local().await;
            IpcResponse {
                ok: true,
                value: json!({ "reset": true }),
                screenshot: None,
                error: None,
                error_kind: None,
            }
        }
        "dispatch" => {
            let Some(tool) = req.tool.as_deref() else {
                return IpcResponse {
                    ok: false,
                    value: Value::Null,
                    screenshot: None,
                    error: Some("missing 'tool' field".into()),
                    error_kind: Some("invalid_argument".into()),
                };
            };
            match session.dispatch_tool_local(tool, &req.args).await {
                Ok(mut res) => {
                    if matches!(tool, "diagnostics" | "check_permissions") {
                        if let Some(obj) = res.value.as_object_mut() {
                            obj.insert("via_helper".into(), json!(true));
                            obj.insert("supports_element_query".into(), json!(true));
                            obj.insert("helper_pid".into(), json!(std::process::id()));
                            obj.insert("helper_socket".into(), json!(socket_display));
                        }
                    }
                    let screenshot = res.screenshot.map(|shot| IpcScreenshot {
                        width: shot.width,
                        height: shot.height,
                        mime_type: shot.mime_type,
                        base64: base64::engine::general_purpose::STANDARD.encode(&shot.png_bytes),
                    });
                    IpcResponse {
                        ok: true,
                        value: res.value,
                        screenshot,
                        error: None,
                        error_kind: None,
                    }
                }
                Err(err) => IpcResponse {
                    ok: false,
                    value: Value::Null,
                    screenshot: None,
                    error: Some(error_detail(&err).to_owned()),
                    error_kind: Some(error_kind(&err).into()),
                },
            }
        }
        other => IpcResponse {
            ok: false,
            value: Value::Null,
            screenshot: None,
            error: Some(format!("unknown IPC method '{other}'")),
            error_kind: Some("invalid_argument".into()),
        },
    }
}

#[cfg(test)]
mod socket_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_helper_reports_limitations_without_changing_readiness() {
        let mut diag = json!({"ready":true,"hints":[]});
        note_legacy_helper(&mut diag);
        assert_eq!(diag["ready"], true);
        assert!(diag["hints"][0].as_str().unwrap().contains("getAXStateAndScreenshot"));
    }

    #[test]
    fn helper_errors_keep_their_variant_and_one_prefix() {
        for err in [
            CuaError::PermissionDenied("grant Accessibility".into()),
            CuaError::SafetyDenied("blocked app".into()),
            CuaError::InvalidArgument("bad index".into()),
            CuaError::NotFound("no visible window matching 'X'".into()),
            CuaError::StaleElement("refresh the tree".into()),
            CuaError::Unsupported("no AX".into()),
            CuaError::VerificationFailed("value unchanged".into()),
            CuaError::UncertainDelivery("no ack".into()),
            CuaError::Platform("socket closed".into()),
        ] {
            let rebuilt = error_from_kind(Some(error_kind(&err)), error_detail(&err).to_owned());
            assert_eq!(rebuilt.to_string(), err.to_string());
            assert_eq!(error_kind(&rebuilt), error_kind(&err));
        }
    }

    #[test]
    fn an_older_helper_full_message_is_not_prefixed_twice() {
        let err = error_from_kind(
            Some("not_found"),
            "target not found: no visible macOS window matching 'Accessibility Inspector'".into(),
        );
        assert_eq!(
            err.to_string(),
            "target not found: no visible macOS window matching 'Accessibility Inspector'"
        );
    }
}
