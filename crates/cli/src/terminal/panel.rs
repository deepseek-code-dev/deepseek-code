//! Alternate-screen panels and the cursor shared with inline pickers.
use super::input::editor::{DisplayLine, Screen};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{DisableBracketedPaste, EnableBracketedPaste},
    execute, terminal,
};
use std::io;

/// Keep the cursor hidden for the lifetime of a non-editable view, including
/// early returns from its input loop. Searchable pickers keep their caret.
pub(super) struct HiddenCursor;

impl HiddenCursor {
    pub(super) fn hide() -> io::Result<Self> {
        let guard = Self;
        execute!(crate::terminal_output::stderr(), Hide)?;
        Ok(guard)
    }
}

impl Drop for HiddenCursor {
    fn drop(&mut self) {
        let _ = execute!(crate::terminal_output::stderr(), Show);
    }
}

#[derive(Default)]
pub(crate) struct PanelFrame {
    screen: Screen,
    hidden: Option<HiddenCursor>,
}

impl PanelFrame {
    pub(crate) fn draw(
        &mut self,
        lines: &[DisplayLine],
        cursor: Option<(usize, usize)>,
    ) -> io::Result<()> {
        // Hide before leaving an input and show only after positioning the new
        // caret. An unchanged poll must not emit any terminal commands.
        if cursor.is_none() && self.hidden.is_none() {
            self.hidden = Some(HiddenCursor::hide()?);
        }
        let (row, col) = cursor.unwrap_or_default();
        self.screen.draw(lines, row, col)?;
        if cursor.is_some() {
            self.hidden = None;
        }
        Ok(())
    }

    pub(crate) fn resized(&mut self, rows: u16) -> io::Result<()> {
        self.screen.resized(rows)?;
        self.screen.reflow();
        Ok(())
    }
}

pub(crate) struct PanelScreen {
    pub(crate) frame: PanelFrame,
    was_raw: bool,
}

impl PanelScreen {
    pub(crate) fn enter() -> io::Result<Self> {
        super::release_handoff();
        let was_raw = terminal::is_raw_mode_enabled()?;
        if !was_raw {
            terminal::enable_raw_mode()?;
        }
        let panel = Self {
            frame: PanelFrame {
                hidden: Some(HiddenCursor),
                ..PanelFrame::default()
            },
            was_raw,
        };
        execute!(
            crate::terminal_output::stderr(),
            terminal::EnterAlternateScreen,
            Hide,
            terminal::Clear(terminal::ClearType::All),
            MoveTo(0, 0),
            EnableBracketedPaste
        )?;
        Ok(panel)
    }
}

impl Drop for PanelScreen {
    fn drop(&mut self) {
        let _ = execute!(
            crate::terminal_output::stderr(),
            DisableBracketedPaste,
            terminal::LeaveAlternateScreen
        );
        if !self.was_raw {
            let _ = terminal::disable_raw_mode();
        }
    }
}
