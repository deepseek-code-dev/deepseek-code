use std::{
    io::{self, Error, ErrorKind, Write},
    time::Duration,
};

use crate::{
    event::{filter::CursorPositionFilter, poll_internal, read_internal, InternalEvent},
    terminal::{disable_raw_mode, enable_raw_mode, sys::is_raw_mode_enabled},
};

/// Returns the cursor position (column, row).
///
/// The top left cell is represented as `(0, 0)`.
///
/// On unix systems, this function will block and possibly time out while
/// [`crossterm::event::read`](crate::event::read) or [`crossterm::event::poll`](crate::event::poll) are being called.
pub fn position() -> io::Result<(u16, u16)> {
    if is_raw_mode_enabled() {
        read_position_raw()
    } else {
        read_position()
    }
}

fn read_position() -> io::Result<(u16, u16)> {
    enable_raw_mode()?;
    let pos = read_position_raw();
    disable_raw_mode()?;
    pos
}

fn read_position_raw() -> io::Result<(u16, u16)> {
    query_position_raw().map_err(|err| match err {
        PositionError::Write(err) | PositionError::Read(err) => err,
    })
}

/// Which half of a cursor position request failed.
#[derive(Debug)]
pub enum PositionError {
    /// Writing or flushing the request on stdout.
    Write(io::Error),
    /// Waiting for or reading the reply from the terminal.
    Read(io::Error),
}

/// Query an already raw terminal, preserving the failing operation.
pub fn query_position_raw() -> Result<(u16, u16), PositionError> {
    // CPR has no request ID. Until a late reply is consumed, issuing another
    // DSR could mistake it for the new position. Ordinary event reads filter
    // out CPRs, so the old one remains available here without eating keys.
    static OUTSTANDING: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let mut outstanding = OUTSTANDING.lock().unwrap_or_else(|e| e.into_inner());
    if *outstanding {
        read_report(Duration::ZERO).map_err(PositionError::Read)?;
        *outstanding = false;
    }
    let mut stdout = io::stdout();
    stdout.write_all(b"\x1B[6n").map_err(PositionError::Write)?;
    *outstanding = true;
    stdout.flush().map_err(PositionError::Write)?;
    let position = read_report(Duration::from_secs(2)).map_err(PositionError::Read)?;
    *outstanding = false;
    Ok(position)
}

fn read_report(timeout: Duration) -> io::Result<(u16, u16)> {
    if !poll_internal(Some(timeout), &CursorPositionFilter)? {
        return Err(Error::new(
            ErrorKind::TimedOut,
            "The cursor position could not be read within a normal duration",
        ));
    }
    match read_internal(&CursorPositionFilter)? {
        InternalEvent::CursorPosition(x, y) => Ok((x, y)),
        _ => unreachable!("cursor position filter returned a different event"),
    }
}
