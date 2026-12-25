//! The input line: text, cursor and layout. Drawing is left to the caller.
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub struct Input {
    text: String,
    /// Byte offset at a grapheme boundary.
    cursor: usize,
    sent: Vec<String>,
    /// Position in `sent` while browsing, and the draft it replaced.
    browsing: Option<(usize, String)>,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn set(&mut self, text: &str) {
        self.text = text.to_owned();
        self.cursor = text.len();
        self.browsing = None;
    }
    /// Takes the text as a sent prompt.
    pub fn send(&mut self) -> String {
        let text = std::mem::take(&mut self.text);
        self.set("");
        if self.sent.last() != Some(&text) {
            self.sent.push(text.clone());
        }
        text
    }
    /// Pasted and typed text; terminal control characters never enter it.
    pub fn insert(&mut self, text: &str) {
        let text: String = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\t', "    ")
            .chars()
            .filter(|ch| !ch.is_control() || *ch == '\n')
            .collect();
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
    }
    fn before(&self) -> usize {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(at, _)| at)
    }
    fn after(&self) -> usize {
        let next = self.text[self.cursor..].graphemes(true).next();
        self.cursor + next.map_or(0, str::len)
    }
    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |at| at + 1)
    }
    fn line_end(&self) -> usize {
        let rest = self.text[self.cursor..].find('\n');
        rest.map_or(self.text.len(), |at| self.cursor + at)
    }
    fn remove(&mut self, from: usize, to: usize) {
        self.text.drain(from..to);
        self.cursor = from;
    }
    pub fn left(&mut self) {
        self.cursor = self.before();
    }
    pub fn right(&mut self) {
        self.cursor = self.after();
    }
    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }
    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }
    pub fn end_of_text(&mut self) {
        self.cursor = self.text.len();
    }
    pub fn backspace(&mut self) {
        self.remove(self.before(), self.cursor);
    }
    pub fn delete(&mut self) {
        self.remove(self.cursor, self.after());
    }
    pub fn delete_word(&mut self) {
        let head = self.text[..self.cursor].trim_end();
        let from = head
            .char_indices()
            .rev()
            .find(|(_, ch)| ch.is_whitespace())
            .map_or(0, |(at, ch)| at + ch.len_utf8());
        self.remove(from, self.cursor);
    }
    pub fn delete_to_start(&mut self) {
        self.remove(self.line_start(), self.cursor);
    }
    pub fn delete_to_end(&mut self) {
        self.remove(self.cursor, self.line_end());
    }
    /// Turns a backslash before the cursor into a line break.
    pub fn continue_line(&mut self) -> bool {
        let escaped = self.text[..self.cursor].ends_with('\\');
        if escaped {
            self.backspace();
            self.insert("\n");
        }
        escaped
    }

    /// Moves between the rows shown, then through the prompts sent before.
    pub fn vertical(&mut self, down: bool, width: usize) {
        let (rows, row, col) = self.layout(width);
        let target = if down { row + 1 } else { row.wrapping_sub(1) };
        if let Some((start, text)) = rows.get(target) {
            let mut cells = 0;
            let mut at = *start;
            for grapheme in text.graphemes(true) {
                if cells + grapheme.width() > col {
                    break;
                }
                cells += grapheme.width();
                at += grapheme.len();
            }
            self.cursor = at;
            return;
        }
        let index = match (&self.browsing, down) {
            (None, true) => return,
            (None, false) => self.sent.len().checked_sub(1),
            (Some((index, _)), true) => Some(index + 1),
            (Some((index, _)), false) => index.checked_sub(1),
        };
        let Some(index) = index else { return };
        let draft = match self.browsing.take() {
            Some((_, draft)) => draft,
            None => self.text.clone(),
        };
        match self.sent.get(index).cloned() {
            Some(text) => {
                self.set(&text);
                self.browsing = Some((index, draft));
            }
            None => self.set(&draft),
        }
    }

    /// The rows as (byte offset, text), and the cursor's row and column.
    pub fn layout(&self, width: usize) -> (Vec<(usize, String)>, usize, usize) {
        let width = width.max(2);
        let mut rows = vec![(0, String::new())];
        let mut cells = 0;
        let mut cursor = (0, 0);
        for (at, grapheme) in self.text.grapheme_indices(true) {
            let size = grapheme.width();
            if grapheme != "\n" && cells + size > width {
                rows.push((at, String::new()));
                cells = 0;
            }
            if at == self.cursor {
                cursor = (rows.len() - 1, cells);
            }
            if grapheme == "\n" {
                rows.push((at + 1, String::new()));
                cells = 0;
            } else {
                rows.last_mut().unwrap().1.push_str(grapheme);
                cells += size;
            }
        }
        if self.cursor == self.text.len() {
            if cells >= width {
                rows.push((self.cursor, String::new()));
                cells = 0;
            }
            cursor = (rows.len() - 1, cells);
        }
        (rows, cursor.0, cursor.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(input: &Input, width: usize) -> Vec<String> {
        input.layout(width).0.into_iter().map(|row| row.1).collect()
    }

    #[test]
    fn edits_whole_graphemes_and_words() {
        let mut input = Input::default();
        input.insert("查看 e\u{301}👨‍👩‍👧\x1b[31m\tx");
        assert_eq!(input.text(), "查看 e\u{301}👨‍👩‍👧[31m    x");
        input.set("a e\u{301}👨‍👩‍👧");
        input.backspace();
        assert_eq!(input.text(), "a e\u{301}");
        input.left();
        input.delete();
        assert_eq!(input.text(), "a ");
        input.set("run  中文 test  ");
        input.delete_word();
        assert_eq!(input.text(), "run  中文 ");
        input.home();
        input.delete_to_end();
        assert_eq!(input.text(), "");
    }

    #[test]
    fn wide_text_wraps_and_the_cursor_follows_the_rows() {
        let mut input = Input::default();
        input.insert("一二三\nab");
        assert_eq!(rows(&input, 5), ["一二", "三", "ab"]);
        assert_eq!((input.layout(5).1, input.layout(5).2), (2, 2));
        input.vertical(false, 5);
        input.vertical(false, 5);
        input.insert("x");
        assert_eq!(input.text(), "一x二三\nab");
        input.set("abcd");
        // The cursor after a full row needs a cell of its own.
        assert_eq!((input.layout(4).1, input.layout(4).2), (1, 0));
    }

    #[test]
    fn sent_prompts_come_back_and_keep_the_draft() {
        let mut input = Input::default();
        for text in ["one", "two", "two"] {
            input.set(text);
            input.send();
        }
        input.insert("draft");
        for (down, text) in [
            (false, "two"),
            (false, "one"),
            (false, "one"),
            (true, "two"),
            (true, "draft"),
            (true, "draft"),
        ] {
            input.vertical(down, 40);
            assert_eq!(input.text(), text);
        }
        input.set("a\\");
        assert!(input.continue_line());
        assert_eq!(input.text(), "a\n");
        assert!(!input.continue_line());
    }
}
