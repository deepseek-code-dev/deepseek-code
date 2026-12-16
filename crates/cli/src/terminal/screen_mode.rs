//! Own the alternate screen for the entire REPL, restoring it on every exit.
use crossterm::{
    cursor::MoveTo,
    execute,
    terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io::{self, IsTerminal};
use std::sync::atomic::{AtomicBool, Ordering};

static FULLSCREEN_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(crate) fn is_fullscreen() -> bool {
    FULLSCREEN_ACTIVE.load(Ordering::SeqCst)
}

#[derive(Default)]
pub struct ScreenMode {
    fullscreen: bool,
}
impl ScreenMode {
    /// Returns true when the new screen needs its transcript replayed.
    pub fn set(&mut self, mode: &str) -> io::Result<bool> {
        let fullscreen =
            mode == "fullscreen" && !crate::terminal::screen_reader() && io::stderr().is_terminal();
        if fullscreen == self.fullscreen {
            return Ok(false);
        }
        if fullscreen {
            execute!(
                crate::terminal_output::stderr(),
                EnterAlternateScreen,
                Clear(ClearType::All),
                MoveTo(0, 0)
            )?;
        } else {
            execute!(crate::terminal_output::stderr(), LeaveAlternateScreen)?;
        }
        self.fullscreen = fullscreen;
        FULLSCREEN_ACTIVE.store(fullscreen, Ordering::SeqCst);
        Ok(fullscreen)
    }
}
impl Drop for ScreenMode {
    fn drop(&mut self) {
        if self.fullscreen {
            FULLSCREEN_ACTIVE.store(false, Ordering::SeqCst);
            let _ = execute!(crate::terminal_output::stderr(), LeaveAlternateScreen);
        }
    }
}

/// A blocked renderer may never run its raw-mode guard. Retain the original
/// console state and a restore lane before the first frontend can change it.
pub(crate) fn reserve_exit_restore(
) -> io::Result<Option<std::sync::mpsc::SyncSender<std::time::Instant>>> {
    if !io::stdin().is_terminal() {
        return Ok(None);
    }
    const RESET: &[u8] =
        b"\x1b[?1006l\x1b[?1015l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?2004l\x1b[?25h";
    let interactive = io::stderr().is_terminal() && !crate::terminal::screen_reader();
    #[cfg(unix)]
    let restore = {
        use std::os::fd::{AsFd, AsRawFd};
        use std::os::unix::fs::OpenOptionsExt;
        let tty = io::stdin().as_fd().try_clone_to_owned()?;
        // A separate open file description avoids changing the shell's flags
        // or waiting on the stalled renderer's stderr lock or full output queue.
        let output = if interactive {
            std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
                .open("/dev/tty")
                .ok()
        } else {
            None
        };
        let mut initial = std::mem::MaybeUninit::uninit();
        if unsafe { libc::tcgetattr(tty.as_raw_fd(), initial.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let initial = unsafe { initial.assume_init() };
        move || {
            let fd = tty.as_raw_fd();
            if let Some(mut out) = output {
                let _ = io::Write::write_all(&mut out, RESET);
            }
            unsafe {
                if interactive {
                    libc::tcflush(fd, libc::TCIFLUSH);
                }
                libc::tcsetattr(fd, libc::TCSANOW, &initial);
            }
        }
    };
    #[cfg(windows)]
    let restore = {
        let modes = ConsoleModes::capture();
        move || {
            if interactive {
                // Bypass the renderer's stderr lock. Legacy consoles use the
                // input mode bits instead of VT sequences.
                unsafe {
                    let output = GetStdHandle(-12i32 as u32);
                    let mut mode = 0;
                    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 4;
                    if GetConsoleMode(output, &mut mode) != 0
                        && mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0
                    {
                        let mut written = 0;
                        WriteFile(
                            output,
                            RESET.as_ptr(),
                            RESET.len() as u32,
                            &mut written,
                            std::ptr::null_mut(),
                        );
                    }
                }
                discard_console_input();
            }
            drop(modes);
        }
    };
    let (send, receive) = std::sync::mpsc::sync_channel::<std::time::Instant>(1);
    std::thread::Builder::new()
        .name("dcl-restore".into())
        .spawn(move || {
            if let Ok(end) = receive.recv() {
                std::thread::sleep(end.saturating_duration_since(std::time::Instant::now()));
                restore();
            }
        })?;
    Ok(Some(send))
}

/// Final safety net: restore the shell's exact console modes after all TUI guards.
#[cfg(windows)]
pub struct ConsoleModes(Vec<(usize, u32)>);
#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
    fn GetConsoleMode(handle: *mut std::ffi::c_void, mode: *mut u32) -> i32;
    fn SetConsoleMode(handle: *mut std::ffi::c_void, mode: u32) -> i32;
    fn FlushConsoleInputBuffer(handle: *mut std::ffi::c_void) -> i32;
    fn WriteFile(
        handle: *mut std::ffi::c_void,
        bytes: *const u8,
        len: u32,
        written: *mut u32,
        overlapped: *mut std::ffi::c_void,
    ) -> i32;
}

#[cfg(windows)]
fn discard_console_input() {
    const ENABLE_MOUSE_INPUT: u32 = 0x0010;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;
    unsafe {
        let input = GetStdHandle(-10i32 as u32);
        let mut mode = 0;
        if GetConsoleMode(input, &mut mode) != 0 {
            SetConsoleMode(
                input,
                mode & !(ENABLE_MOUSE_INPUT | ENABLE_VIRTUAL_TERMINAL_INPUT),
            );
            FlushConsoleInputBuffer(input);
        }
    }
}
#[cfg(windows)]
impl ConsoleModes {
    pub fn capture() -> Self {
        let mut modes = Vec::new();
        for which in [-10i32, -11, -12] {
            unsafe {
                let handle = GetStdHandle(which as u32);
                let mut mode = 0;
                if GetConsoleMode(handle, &mut mode) != 0 {
                    modes.push((handle as usize, mode));
                }
            }
        }
        Self(modes)
    }
}
#[cfg(windows)]
impl Drop for ConsoleModes {
    fn drop(&mut self) {
        for &(handle, mode) in &self.0 {
            unsafe {
                SetConsoleMode(handle as *mut _, mode);
            }
        }
    }
}

/// Called after disabling mouse and bracketed paste. Only a real exit may
/// discard queued input: a view handoff must keep typeahead for its successor.
pub(super) fn restore_input(exiting: bool) {
    if exiting || std::thread::panicking() || crate::signals::terminating() {
        #[cfg(unix)]
        unsafe {
            libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
        }
        #[cfg(windows)]
        discard_console_input();
    }
    let _ = crossterm::terminal::disable_raw_mode();
}

/// Restore terminal input/cursor modes on exit without wiping the main screen buffer.
pub struct ExitCleanup(pub bool);
impl Drop for ExitCleanup {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        use crossterm::{
            cursor::Show,
            event::{DisableBracketedPaste, DisableMouseCapture},
            style::ResetColor,
        };
        let _ = execute!(
            crate::terminal_output::stderr(),
            DisableMouseCapture,
            DisableBracketedPaste,
            ResetColor,
            Show
        );
        restore_input(true);
    }
}
