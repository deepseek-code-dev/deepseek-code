//! Pipe reading for Windows.
//!
//! Reads on the calling thread: each shell has a thread of its own. A thread from
//! tokio's pool would run out when substitutions nest deeply, and then every script
//! in the process would wait for another one.

use std::io::{self, Read};

pub(crate) struct AsyncPipeReader(std::io::PipeReader);

impl AsyncPipeReader {
    #[allow(clippy::unnecessary_wraps, reason = "can fail on other platforms")]
    pub(crate) const fn new(reader: std::io::PipeReader) -> io::Result<Self> {
        Ok(Self(reader))
    }

    #[allow(
        clippy::unused_async,
        reason = "waits without blocking on other platforms"
    )]
    pub(crate) async fn read_to_string(&mut self) -> io::Result<String> {
        let limit = crate::limits::Limits::get().value + 1;
        let mut bytes = Vec::new();
        let mut buffer = vec![0; 64 * 1024];
        while bytes.len() < limit {
            crate::scripts::wait_to_read(|timeout| {
                crate::sys::pipes::wait_to_read(&self.0, timeout)
            })?;
            match self.0.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => bytes.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        bytes.truncate(limit);
        Ok(String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }
}
