//! Anonymous pipes backed by the operating system.

pub(crate) use std::io::{PipeReader, PipeWriter, pipe};

/// Waits for up to `limit` until a read from the pipe wouldn't block.
#[cfg(unix)]
pub(crate) fn wait_to_read(
    reader: &std::io::PipeReader,
    limit: std::time::Duration,
) -> std::io::Result<bool> {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::os::fd::AsFd;

    let timeout = PollTimeout::try_from(limit).unwrap_or(PollTimeout::MAX);
    match poll(
        &mut [PollFd::new(reader.as_fd(), PollFlags::POLLIN)],
        timeout,
    ) {
        Ok(ready) => Ok(ready > 0),
        Err(nix::errno::Errno::EINTR) => Ok(false),
        Err(errno) => Err(errno.into()),
    }
}

/// Waits for up to `limit` until a read from the pipe wouldn't block.
#[cfg(windows)]
pub(crate) fn wait_to_read(
    reader: &std::io::PipeReader,
    limit: std::time::Duration,
) -> std::io::Result<bool> {
    use std::{ffi::c_void, os::windows::io::AsRawHandle, ptr::null_mut};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn PeekNamedPipe(
            pipe: *mut c_void,
            buffer: *mut c_void,
            buffer_size: u32,
            bytes_read: *mut u32,
            total_available: *mut u32,
            left_in_message: *mut u32,
        ) -> i32;
    }

    // Anonymous pipes can't be waited for, so look again after ever longer pauses, which
    // are in proportion to how long the caller is willing to wait.
    let deadline = std::time::Instant::now() + limit;
    let mut pause = limit / 100;
    let longest = (limit / 4).max(std::time::Duration::from_micros(100));
    loop {
        let mut available = 0;
        // SAFETY: the handle is open for as long as `reader` is borrowed, and the only
        // pointer that isn't null is to a live local.
        let peeked = unsafe {
            PeekNamedPipe(
                reader.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &raw mut available,
                null_mut(),
            )
        };
        // On failure, such as at the end of the pipe, let the read report it.
        if peeked == 0 || available > 0 {
            return Ok(true);
        }
        if std::time::Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(pause);
        pause = (pause * 2).clamp(std::time::Duration::from_micros(100), longest);
    }
}
