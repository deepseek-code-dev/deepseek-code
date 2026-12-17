//! The helper can only receive a value. It cannot ask the frontend to resolve a reference.
use super::*;
pub use crate::platform::macos::secure::SecureTarget;
use std::os::fd::AsRawFd;
use std::time::Duration;
use zeroize::Zeroizing;

pub(super) const METHOD: &str = "secure_field_v1";
const MAX_BYTES: usize = 16 * 1024;
const TIMEOUT: Duration = Duration::from_secs(8);

extern "C" {
    fn dc_trusted_helper(fd: i32) -> bool;
    fn dc_same_user(fd: i32) -> bool;
}

fn refused() -> CuaError {
    CuaError::SafetyDenied("No matching focused, writable native secure field".into())
}

fn uncertain() -> CuaError {
    CuaError::UncertainDelivery("Password write not confirmed; do not replay".into())
}

fn password(resolve: impl FnOnce() -> Option<Zeroizing<String>>) -> CuaResult<Zeroizing<String>> {
    resolve()
        .filter(|v| (1..=MAX_BYTES).contains(&v.len()))
        .ok_or_else(|| {
            CuaError::SafetyDenied("Vault field unavailable or invalid; check /vault".into())
        })
}

/// Called only by the foreground host, outside the JS and MCP dispatch tables.
pub async fn fill_secure_field(
    target: SecureTarget,
    resolve: impl FnOnce() -> Option<Zeroizing<String>>,
) -> CuaResult<()> {
    if !target.valid() {
        return Err(refused());
    }
    if !is_force_local() {
        match Connection::open(&default_socket_path()).await {
            Ok(mut connection) => {
                // The audit token belongs to this connection, including across a socket rebind.
                if !unsafe { dc_trusted_helper(connection.stream.get_ref().as_raw_fd()) } {
                    return Err(CuaError::SafetyDenied(
                        "Unverified Computer Use Helper".into(),
                    ));
                }
                let diag = connection
                    .negotiate(true)
                    .await?
                    .diagnostics
                    .ok_or_else(refused)?;
                if diag["supports_secure_field_v1"] != true {
                    return Err(CuaError::Unsupported(
                        "Update the signed Computer Use Helper for Vault fill".into(),
                    ));
                }
                if diag["ready"] != true || !connection.stream.buffer().is_empty() {
                    return Err(refused());
                }
                let mut stream = connection.stream.into_inner();
                return tokio::time::timeout(TIMEOUT, send(&mut stream, &target, resolve))
                    .await
                    .map_err(|_| uncertain())?;
            }
            Err(ProbeError::Connect(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(CuaError::Platform("Computer Use Helper unavailable".into())),
        }
    }
    let field = target.focused_field().ok_or_else(refused)?;
    let secret = password(resolve)?;
    target
        .write_once(&field, &secret)
        .then_some(())
        .ok_or_else(uncertain)
}

async fn send(
    stream: &mut UnixStream,
    target: &SecureTarget,
    resolve: impl FnOnce() -> Option<Zeroizing<String>>,
) -> CuaResult<()> {
    let mut header =
        serde_json::to_vec(&json!({"method": METHOD, "args": target})).map_err(|_| refused())?;
    header.push(b'\n');
    stream.write_all(&header).await.map_err(|_| refused())?;
    if !matches!(stream.read_u8().await, Ok(b'R')) {
        return Err(refused());
    }
    let secret = password(resolve)?;
    stream
        .write_u16(secret.len() as u16)
        .await
        .map_err(|_| uncertain())?;
    stream
        .write_all(secret.as_bytes())
        .await
        .map_err(|_| uncertain())?;
    drop(secret);
    match stream.read_u8().await {
        Ok(b'Y') => Ok(()),
        _ => Err(uncertain()),
    }
}

pub(super) async fn receive(socket: UnixStream, args: Value) -> CuaResult<()> {
    if !unsafe { dc_same_user(socket.as_raw_fd()) } {
        return Err(refused());
    }
    let target: SecureTarget = serde_json::from_value(args).map_err(|_| refused())?;
    let mut stream = socket.into_std().map_err(|_| refused())?;
    // Keep the same retained AX object on one thread across the challenge.
    tokio::task::spawn_blocking(move || {
        stream.set_nonblocking(false).map_err(|_| refused())?;
        stream
            .set_read_timeout(Some(TIMEOUT))
            .map_err(|_| refused())?;
        stream
            .set_write_timeout(Some(TIMEOUT))
            .map_err(|_| refused())?;
        let field = target.focused_field().ok_or_else(refused)?;
        receive_value(&mut stream, |value| target.write_once(&field, value))
    })
    .await
    .map_err(|_| uncertain())?
}

fn receive_value(
    stream: &mut std::os::unix::net::UnixStream,
    write_once: impl FnOnce(&str) -> bool,
) -> CuaResult<()> {
    use std::io::{Read, Write};
    stream.write_all(b"R").map_err(|_| refused())?;
    let mut size = [0; 2];
    stream.read_exact(&mut size).map_err(|_| refused())?;
    let len = u16::from_be_bytes(size) as usize;
    if !(1..=MAX_BYTES).contains(&len) {
        return Err(refused());
    }
    let mut bytes = Zeroizing::new(vec![0; len]);
    stream.read_exact(&mut bytes).map_err(|_| refused())?;
    let value = std::str::from_utf8(&bytes).map_err(|_| refused())?;
    if !write_once(value) {
        return Err(uncertain());
    }
    drop(bytes);
    stream.write_all(b"Y").map_err(|_| uncertain())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> SecureTarget {
        serde_json::from_value(json!({
            "app":"Fixture", "pid":123, "window_id":"33", "identifier":"login.password",
            "cdhash":"a".repeat(40)
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn one_binary_frame_only_after_ready_and_no_replay_on_lost_ack() {
        const FIXTURE: &str = "test\n多字节\"value";
        for accept in [true, false] {
            let (mut client, server) = UnixStream::pair().unwrap();
            let peer = tokio::spawn(async move {
                let mut reader = BufReader::new(server);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap(),
                    json!({"method":METHOD,"args":target()})
                );
                assert!(reader.buffer().is_empty());
                let mut stream = reader.into_inner().into_std().unwrap();
                tokio::task::spawn_blocking(move || {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                    receive_value(&mut stream, |value| {
                        assert!(value == FIXTURE);
                        accept
                    })
                })
                .await
                .unwrap()
            });
            let result = send(&mut client, &target(), || {
                Some(Zeroizing::new(FIXTURE.into()))
            })
            .await;
            drop(client);
            assert_eq!(peer.await.unwrap().is_ok(), accept);
            if accept {
                result.unwrap();
            } else {
                assert!(matches!(result, Err(CuaError::UncertainDelivery(_))));
                assert!(!result.unwrap_err().to_string().contains(FIXTURE));
            }
        }
    }

    #[tokio::test]
    async fn denial_or_legacy_response_never_resolves_a_field() {
        for reply in [b'N', b'{'] {
            let (mut client, mut server) = UnixStream::pair().unwrap();
            server.write_u8(reply).await.unwrap();
            let result = send(&mut client, &target(), || panic!("unexpected resolution")).await;
            assert!(matches!(result, Err(CuaError::SafetyDenied(_))));
        }
        assert!(password(|| None).is_err());
        for n in [0, MAX_BYTES + 1] {
            assert!(password(|| Some(Zeroizing::new("x".repeat(n)))).is_err());
        }
    }

    #[tokio::test]
    async fn untrusted_peer_and_invalid_targets_are_rejected_before_lookup() {
        let (client, _server) = UnixStream::pair().unwrap();
        assert!(!unsafe { dc_trusted_helper(client.as_raw_fd()) });
        for (key, value) in [
            ("app", json!("1Password")),
            ("pid", json!(0)),
            ("window_id", json!("")),
            ("identifier", json!("\n")),
            ("cdhash", json!("not-a-hash")),
        ] {
            let mut args = json!(target());
            args[key] = value;
            let bad = serde_json::from_value(args).unwrap();
            assert!(fill_secure_field(bad, || panic!("unexpected resolution"))
                .await
                .is_err());
        }
    }

    #[tokio::test]
    #[ignore = "read-only: requires a running certificate-signed managed macOS helper"]
    async fn verify_installed_helper_peer() {
        let mut peer = Connection::open(&default_socket_path()).await.unwrap();
        assert!(unsafe { dc_trusted_helper(peer.stream.get_ref().as_raw_fd()) });
        let diag = peer.negotiate(true).await.unwrap().diagnostics.unwrap();
        println!(
            "supports_secure_field_v1={}",
            diag["supports_secure_field_v1"] == true
        );
    }
}
