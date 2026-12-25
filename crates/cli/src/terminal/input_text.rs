//! The text of an input box and the keys that edit it, shared by the prompt
//! between turns and the one shown while a turn runs.
use super::paste_input::Pastes;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Default, Clone)]
pub(crate) struct InputText {
    pub chars: Vec<char>,
    pub cursor: usize,
    pub pastes: Pastes,
}

impl InputText {
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn set(&mut self, text: &str) {
        *self = Self::default();
        self.insert(text);
    }

    pub fn take(&mut self) -> String {
        std::mem::take(self).chars.into_iter().collect()
    }

    pub fn insert(&mut self, text: &str) {
        self.pastes.insert(&mut self.chars, &mut self.cursor, text);
    }

    /// Inserts pasted text, folded when long. Returns a warning to show.
    pub fn paste(&mut self, text: &str) -> Option<String> {
        self.pastes.paste(&mut self.chars, &mut self.cursor, text)
    }

    pub fn into_pending(self) -> super::input::PendingDraft {
        super::input::PendingDraft {
            text: self.text(),
            cursor: Some(self.cursor),
            pastes: self.pastes,
        }
    }

    /// Removes a range that touches the cursor, which ends at its start.
    pub fn cut(&mut self, range: std::ops::Range<usize>) -> String {
        self.pastes.delete(range.clone());
        self.cursor = range.start;
        self.chars.drain(range).collect()
    }

    /// Moves between the rows of a text of several lines, as shown after `prompt`.
    pub fn move_row(&mut self, prompt: &str, down: bool) -> bool {
        let width = (super::size().0 as usize).saturating_sub(1).max(4);
        let cursor =
            super::prompt_display::vertical_cursor(prompt, &self.chars, self.cursor, width, down);
        self.cursor = cursor.unwrap_or(self.cursor);
        cursor.is_some()
    }

    /// Ctrl+A/E, Ctrl+U/K and Ctrl+Y, Ctrl+S to put the text aside and back,
    /// and `\` + Enter. True when the key was one of them.
    pub fn shortcut(&mut self, key: KeyEvent) -> bool {
        let end = self.chars.len();
        if key.code == KeyCode::Enter
            && key.modifiers.is_empty()
            && self.cursor == end
            && self.chars.last() == Some(&'\\')
        {
            self.cut(end - 1..end);
            self.insert("\n");
            return true;
        }
        if !key.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        match key.code {
            KeyCode::Char('a') => self.cursor = 0,
            KeyCode::Char('e') => self.cursor = end,
            KeyCode::Char('u') => self.kill(0..self.cursor),
            KeyCode::Char('k') => self.kill(self.cursor..end),
            KeyCode::Char('y') => {
                let killed = super::killed().clone();
                self.insert(&killed);
            }
            KeyCode::Char('s') => {
                let mut stash = super::stash();
                if !self.chars.is_empty() {
                    *stash = (Some(self.take()), false);
                } else if let Some(text) = stash.0.take() {
                    self.set(&text);
                }
            }
            _ => return false,
        }
        true
    }

    fn kill(&mut self, range: std::ops::Range<usize>) {
        let cut = self.cut(range);
        if !cut.is_empty() {
            *super::killed() = cut;
        }
    }

    /// Typing, deleting and moving by one character, and the keys for a new
    /// line. True when the key was one of them.
    pub fn edit(&mut self, key: KeyEvent) -> bool {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let end = self.chars.len();
        match key.code {
            KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.insert("\n")
            }
            // Works where the terminal keeps Alt+Enter for itself.
            KeyCode::Char('j') if control => self.insert("\n"),
            KeyCode::Char(ch) if !control && !alt => self.insert(ch.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace => {
                if self.cursor > 0 {
                    self.cut(self.cursor - 1..self.cursor);
                }
            }
            KeyCode::Delete => {
                if self.cursor < end {
                    self.cut(self.cursor..self.cursor + 1);
                }
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(end),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = end,
            _ => return false,
        }
        true
    }
}

/// The key that takes back the last change: ctrl+_, which terminals report in
/// several ways.
pub(crate) fn is_undo(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('\x1f')
        || key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('_' | '7' | '/' | '-'))
}

/// Earlier states of an input, whatever changed it.
#[derive(Default)]
pub(crate) struct Undo {
    current: InputText,
    earlier: Vec<InputText>,
}

impl Undo {
    const MOST: usize = 200;

    pub fn new(input: &InputText) -> Self {
        Self {
            current: input.clone(),
            earlier: Vec::new(),
        }
    }

    /// Notes the state of the input. Call it after everything that may change it.
    pub fn record(&mut self, input: &InputText) {
        if input.chars != self.current.chars {
            self.earlier
                .push(std::mem::replace(&mut self.current, input.clone()));
            if self.earlier.len() > Self::MOST {
                self.earlier.remove(0);
            }
        }
        self.current.cursor = input.cursor;
    }

    pub fn back(&mut self, input: &mut InputText) {
        self.record(input);
        if let Some(previous) = self.earlier.pop() {
            self.current = previous.clone();
            *input = previous;
        }
    }

    /// Forgets the earlier states, as after a message is sent.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(input: &mut InputText, code: KeyCode, modifiers: KeyModifiers) -> bool {
        let key = KeyEvent::new(code, modifiers);
        input.shortcut(key) || input.edit(key)
    }

    fn input(text: &str, cursor: usize) -> InputText {
        let mut input = InputText::default();
        input.set(text);
        input.cursor = cursor;
        input
    }

    #[test]
    fn typing_deleting_and_moving_keep_the_cursor_in_place() {
        let mut at = input("中文b", 2);
        for (code, text, cursor) in [
            (KeyCode::Char('x'), "中文xb", 3),
            (KeyCode::Backspace, "中文b", 2),
            (KeyCode::Left, "中文b", 1),
            (KeyCode::Delete, "中b", 1),
            (KeyCode::End, "中b", 2),
            (KeyCode::Right, "中b", 2),
            (KeyCode::Delete, "中b", 2),
            (KeyCode::Home, "中b", 0),
            (KeyCode::Backspace, "中b", 0),
        ] {
            assert!(press(&mut at, code, KeyModifiers::NONE));
            assert_eq!((at.text().as_str(), at.cursor), (text, cursor), "{code:?}");
        }
        assert!(!press(&mut at, KeyCode::Char('f'), KeyModifiers::ALT));
        assert!(
            !press(&mut at, KeyCode::Enter, KeyModifiers::NONE),
            "Enter sends"
        );
    }

    #[test]
    fn every_key_for_a_new_line_works() {
        for (text, code, modifiers) in [
            ("a", KeyCode::Enter, KeyModifiers::SHIFT),
            ("a", KeyCode::Enter, KeyModifiers::ALT),
            ("a", KeyCode::Char('j'), KeyModifiers::CONTROL),
            ("a\\", KeyCode::Enter, KeyModifiers::NONE),
        ] {
            let mut at = input(text, text.len());
            assert!(press(&mut at, code, modifiers));
            assert_eq!((at.text().as_str(), at.cursor), ("a\n", 2), "{code:?}");
        }
    }

    #[test]
    fn undo_takes_back_one_change_at_a_time() {
        let mut at = input("ab", 1);
        let mut undo = Undo::new(&at);
        press(&mut at, KeyCode::Char('x'), KeyModifiers::NONE);
        undo.record(&at);
        at.set("from the history");
        // The latest change counts even when nothing recorded it yet.
        undo.back(&mut at);
        assert_eq!((at.text().as_str(), at.cursor), ("axb", 2));
        undo.back(&mut at);
        undo.back(&mut at);
        assert_eq!((at.text().as_str(), at.cursor), ("ab", 1));
        undo.clear();
        at.take();
        undo.back(&mut at);
        assert_eq!(at.text(), "");
    }
}
