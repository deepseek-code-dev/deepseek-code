//! Drain stderr even after initialization so a full pipe cannot stall JSON-RPC.
//! Never echo arbitrary server output (including split or unlabelled secrets).
use std::{fmt, time::Duration};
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

    pub async fn detail(&mut self) -> Option<Diagnostic> {
        let bytes = tokio::time::timeout(Duration::from_millis(80), &mut self.0)
            .await
            .ok()?
            .ok()?;
        classify(&bytes)
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Diagnostic {
    MissingRustAnalyzer(Option<String>),
    Other(&'static str),
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingRustAnalyzer(toolchain) => {
                f.write_str(crate::servers::RUST_ANALYZER_MISSING)?;
                if let Some(name) = toolchain {
                    write!(f, "\nToolchain: {name}")?;
                }
                Ok(())
            }
            Self::Other(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Diagnostic {}

// Never echo arbitrary stderr (even a quoted custom toolchain can be a path or
// secret). Only accept known rustup channels and host triples on the error line.
fn official_toolchain(line: &str) -> Option<String> {
    let name = line.split_once("toolchain '")?.1.split_once('\'')?.0;
    let (channel, host) = name.split_once('-')?;
    let version = channel.strip_prefix("1.").is_some_and(|v| {
        v.split('.').count() <= 2
            && v.split('.')
                .all(|n| (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
    });
    if !version && !matches!(channel, "stable" | "beta" | "nightly") {
        return None;
    }
    // A pinned channel may include a date, e.g. nightly-2026-01-30.
    let host = match host.split_at_checked(11) {
        Some((date, triple))
            if date.bytes().enumerate().all(|(i, b)| match i {
                4 | 7 | 10 => b == b'-',
                _ => b.is_ascii_digit(),
            }) =>
        {
            triple
        }
        _ => host,
    };
    let (arch, platform) = host.split_once('-')?;
    (matches!(arch, "x86_64" | "i686" | "aarch64" | "armv7" | "riscv64gc")
        && matches!(
            platform,
            "unknown-linux-gnu"
                | "unknown-linux-musl"
                | "unknown-linux-gnueabihf"
                | "apple-darwin"
                | "pc-windows-msvc"
                | "pc-windows-gnu"
                | "unknown-freebsd"
        ))
    .then(|| name.to_owned())
}

fn classify(bytes: &[u8]) -> Option<Diagnostic> {
    let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    if text.trim().is_empty() {
        return None;
    }
    // A missing rust-src or unrelated dependency mentioned by rust-analyzer
    // is not evidence that the server itself needs installing.
    for line in text.lines() {
        let line = line.strip_prefix("error: ").unwrap_or(line);
        let binary = line
            .strip_prefix("unknown binary ")
            .and_then(|s| s.split_whitespace().next());
        if matches!(binary, Some("'rust-analyzer'" | "rust-analyzer"))
            || line.starts_with("'rust-analyzer' is not installed")
            || line.starts_with("rust-analyzer is not installed")
        {
            return Some(Diagnostic::MissingRustAnalyzer(official_toolchain(line)));
        }
    }
    Some(Diagnostic::Other(
        if text.contains("rustup") && text.contains("toolchain") {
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
    ))
}

#[test]
fn rustup_only_reports_known_toolchains_and_the_missing_binary() {
    for name in [
        "stable-x86_64-unknown-linux-gnu",
        "nightly-2026-01-30-aarch64-apple-darwin",
        "1.90.0-x86_64-pc-windows-msvc",
    ] {
        let line = format!("error: 'rust-analyzer' is not installed for the toolchain '{name}'");
        assert_eq!(
            classify(line.as_bytes()),
            Some(Diagnostic::MissingRustAnalyzer(Some(name.into())))
        );
    }
    for name in [
        "private-marker",
        "stable-x86_64-unknown-linux-gnu-private-marker",
        "stable-x86_64-unknown-linux-gnu\x1b[31m",
        "/private/path",
    ] {
        let line = format!("error: unknown binary 'rust-analyzer' in toolchain '{name}'");
        assert_eq!(
            classify(line.as_bytes()),
            Some(Diagnostic::MissingRustAnalyzer(None))
        );
    }
    for line in [
        "rust-analyzer: rust-src is not installed",
        "unknown binary 'other'\nrust-analyzer",
        "error: 'rust-analyzer' is not available for this toolchain",
    ] {
        assert!(matches!(
            classify(line.as_bytes()),
            Some(Diagnostic::Other(_))
        ));
    }
}

#[tokio::test]
async fn stderr_classifies_a_late_failure_without_disclosing_server_output() {
    let mut data = vec![b'x'; 1_000_000];
    data.extend_from_slice(b"\nprivate-marker: out of memory\n");
    let mut stderr = Stderr::drain(std::io::Cursor::new(data));
    assert_eq!(
        stderr.detail().await,
        Some(Diagnostic::Other("Out of memory."))
    );
}
