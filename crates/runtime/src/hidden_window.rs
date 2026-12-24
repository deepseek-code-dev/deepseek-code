//! Desktop has no console on Windows, so each console program it starts (git,
//! node, ssh, ...) would open a black window for as long as it runs. Every
//! background program started on Windows has to be hidden explicitly.

/// `CREATE_NO_WINDOW`: the program gets a console that is never shown, and the
/// programs it starts share it. `creation_flags` replaces earlier flags, so a
/// caller that needs more of them has to include this one.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub trait HideWindow {
    /// Does nothing outside Windows.
    fn hide_window(&mut self) -> &mut Self;
}

impl HideWindow for std::process::Command {
    fn hide_window(&mut self) -> &mut Self {
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(self, CREATE_NO_WINDOW);
        self
    }
}

impl HideWindow for tokio::process::Command {
    fn hide_window(&mut self) -> &mut Self {
        #[cfg(windows)]
        self.creation_flags(CREATE_NO_WINDOW);
        self
    }
}
