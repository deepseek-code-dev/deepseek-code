//! Signal processing utilities

use crate::{error, sys, traps};

macro_rules! signals {
    ($($name:ident = $number:literal),* $(,)?) => {
        /// The signals shells send each other, numbered as on Linux. The system has none.
        #[allow(unnameable_types)]
        #[allow(missing_docs, reason = "these are the usual names")]
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum Signal {
            $($name = $number),*
        }

        impl Signal {
            const ALL: &[Self] = &[$(Self::$name),*];

            /// Converts the signal into its corresponding name as a `&'static str`.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$name => stringify!($name)),*
                }
            }
        }
    };
}

signals! {
    SIGHUP = 1, SIGINT = 2, SIGQUIT = 3, SIGILL = 4, SIGTRAP = 5, SIGABRT = 6, SIGBUS = 7,
    SIGFPE = 8, SIGKILL = 9, SIGUSR1 = 10, SIGSEGV = 11, SIGUSR2 = 12, SIGPIPE = 13,
    SIGALRM = 14, SIGTERM = 15, SIGCHLD = 17, SIGCONT = 18, SIGSTOP = 19, SIGTSTP = 20,
    SIGTTIN = 21, SIGTTOU = 22, SIGURG = 23, SIGWINCH = 28,
}

impl Signal {
    /// Returns an iterator over all possible signals.
    pub fn iterator() -> impl Iterator<Item = Self> {
        Self::ALL.iter().copied()
    }

    /// Creates a `Signal` from a string representation.
    pub fn from_str(s: &str) -> Result<Self, error::Error> {
        Self::iterator()
            .find(|signal| signal.as_str() == s)
            .ok_or_else(|| error::ErrorKind::InvalidSignal(s.into()).into())
    }
}

impl TryFrom<i32> for Signal {
    type Error = error::Error;

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        Self::iterator()
            .find(|signal| *signal as i32 == value)
            .ok_or_else(|| error::ErrorKind::InvalidSignal(value.to_string()).into())
    }
}

pub(crate) fn continue_process(_pid: sys::process::ProcessId) -> Result<(), error::Error> {
    Err(error::ErrorKind::NotSupportedOnThisPlatform("continuing process").into())
}

pub(crate) fn continue_process_group(_pgid: sys::process::ProcessId) -> Result<(), error::Error> {
    Err(error::ErrorKind::NotSupportedOnThisPlatform("continuing process group").into())
}

/// Checks whether a specific process exists and can be signaled.
///
/// This is a stub implementation that returns an error.
pub fn check_signalable(_pid: sys::process::ProcessId) -> Result<(), error::Error> {
    Err(error::ErrorKind::NotSupportedOnThisPlatform("checking process").into())
}

/// Sends a signal to a specific process.
///
/// This is a stub implementation that returns an error.
pub fn kill_process(
    _pid: sys::process::ProcessId,
    _signal: traps::TrapSignal,
) -> Result<(), error::Error> {
    Err(error::ErrorKind::NotSupportedOnThisPlatform("killing process").into())
}

pub(crate) fn check_process_group_signalable(
    _pgid: sys::process::ProcessId,
) -> Result<(), error::Error> {
    Err(error::ErrorKind::NotSupportedOnThisPlatform("checking process group").into())
}

pub(crate) fn kill_process_group(
    _pgid: sys::process::ProcessId,
    _signal: traps::TrapSignal,
) -> Result<(), error::Error> {
    Err(error::ErrorKind::NotSupportedOnThisPlatform("killing process group").into())
}

pub(crate) const fn continue_stopped_on(_signal: traps::TrapSignal) -> bool {
    false
}

pub(crate) fn lead_new_process_group() -> Result<(), error::Error> {
    Ok(())
}

pub(crate) struct FakeSignal {}

impl FakeSignal {
    fn new() -> Self {
        Self {}
    }

    pub async fn recv(&self) {
        futures::future::pending::<()>().await;
    }
}

pub(crate) fn tstp_signal_listener() -> Result<FakeSignal, error::Error> {
    Ok(FakeSignal::new())
}

pub(crate) fn chld_signal_listener() -> Result<FakeSignal, error::Error> {
    Ok(FakeSignal::new())
}

/// Waits for Ctrl-C; on this platform, it never arrives.
pub async fn await_ctrl_c() -> std::io::Result<()> {
    FakeSignal::new().recv().await;
    Ok(())
}

pub(crate) fn mask_sigttou() -> Result<(), error::Error> {
    Ok(())
}

pub(crate) fn poll_for_stopped_children(
    _pid: sys::process::ProcessId,
) -> Result<bool, error::Error> {
    Ok(false)
}

pub(crate) fn poll_for_stopped_child(_pid: sys::process::ProcessId) -> Result<bool, error::Error> {
    Ok(false)
}
