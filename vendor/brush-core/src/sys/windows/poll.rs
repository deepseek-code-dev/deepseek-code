//! Polling for input, for reads with a timeout.

use std::time::Duration;

use crate::openfiles::OpenFile;

/// Waits for up to `timeout` until the file has input. Returns whether it does.
///
/// # Errors
///
/// Returns an error for files that can't be polled, such as a console.
pub fn poll_for_input(file: &OpenFile, timeout: Duration) -> std::io::Result<bool> {
    match file {
        OpenFile::PipeReader(reader) => crate::sys::pipes::wait_to_read(reader, timeout),
        // As in bash, a regular file is always ready.
        OpenFile::File(_) => Ok(true),
        _ => Err(std::io::ErrorKind::Unsupported.into()),
    }
}
