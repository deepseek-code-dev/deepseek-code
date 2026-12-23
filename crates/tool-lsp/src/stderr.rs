//! Drain stderr even after initialization so a full pipe cannot stall JSON-RPC.
//! Never echo arbitrary server output (including split or unlabelled secrets).
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    task::JoinHandle,
};

pub(crate) struct Stderr(JoinHandle<Vec<u8>>);

impl Drop for Stderr {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Stderr {
    pub fn drain(mut stream: impl AsyncRead + Unpin + Send + 'static) -> Self {
        Self(tokio::spawn(async move {
            // The launcher can fail before a noisy backtrace, or the actual
            // failure can follow pages of progress messages.
            const WINDOW: usize = 4096;
            let mut bytes = Vec::with_capacity(2 * WINDOW);
            let mut buffer = [0; WINDOW];
            while let Ok(n) = stream.read(&mut buffer).await {
                if n == 0 {
                    break;
                }
                let excess = (bytes.len() + n).saturating_sub(2 * WINDOW);
                if excess > 0 {
                    bytes.drain(WINDOW..WINDOW + excess);
                    bytes[WINDOW - 1] = b'\n';
                }
                bytes.extend_from_slice(&buffer[..n]);
            }
            bytes
        }))
    }

    pub async fn detail(&mut self) -> Option<&'static str> {
        let bytes = tokio::time::timeout(Duration::from_millis(80), &mut self.0)
            .await
            .ok()?
            .ok()?;
        classify(&bytes)
    }
}

// Only emit fixed descriptions. A denylist cannot reliably remove secrets from
// a truncated command line, stack trace, environment dump or arbitrary plugin.
pub(crate) fn classify(bytes: &[u8]) -> Option<&'static str> {
    let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    if text.trim().is_empty() {
        return None;
    }
    Some(
        if text.contains("rust-analyzer")
            && (text.contains("unknown binary")
                || text.contains("not installed")
                || text.contains("not available")
                || text.contains("not applicable"))
        {
            "rustup shim: rust-analyzer is missing from the selected toolchain. Check `rustup which rust-analyzer` and run `rustup component add rust-analyzer`."
        } else if text.contains("rustup") && text.contains("toolchain") {
            "rustup could not select the toolchain; check `rustup show` and RUSTUP_HOME."
        } else if text.contains("permission denied") || text.contains("access is denied") {
            "Permission denied."
        } else if text.contains("no such file") || text.contains("cannot find module") {
            "Missing file or module."
        } else if text.contains("out of memory") {
            "Out of memory."
        } else {
            "Server diagnostics redacted."
        },
    )
}

#[tokio::test]
async fn stderr_classifies_a_late_failure_without_disclosing_server_output() {
    let mut data = vec![b'x'; 1_000_000];
    data.extend_from_slice(b"\nprivate-marker: out of memory\n");
    let mut stderr = Stderr::drain(std::io::Cursor::new(data));
    assert_eq!(stderr.detail().await, Some("Out of memory."));
}
