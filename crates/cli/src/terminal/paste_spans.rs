use std::{borrow::Cow, io, ops::Range};

/// Character offsets into the editable draft. Labels never enter submitted text.
#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct Pastes(Vec<(Range<usize>, String)>);

impl Pastes {
    pub fn insert(&mut self, chars: &mut Vec<char>, cursor: &mut usize, text: &str) {
        let clean: Vec<_> = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        if clean.is_empty() {
            return;
        }
        let count = clean.len();
        self.0.retain_mut(|(span, _)| {
            if span.start >= *cursor {
                span.start += count;
                span.end += count;
                true
            } else {
                span.end <= *cursor
            }
        });
        chars.splice(*cursor..*cursor, clean);
        *cursor += count;
    }

    pub fn paste(
        &mut self,
        chars: &mut Vec<char>,
        cursor: &mut usize,
        text: &str,
    ) -> Option<String> {
        // The editor rejects /vault arguments before display. Never save them
        // as an attachment first, including when the command is typed in parts.
        let command: String = chars[..*cursor]
            .iter()
            .copied()
            .chain(text.chars())
            .chain(chars[*cursor..].iter().copied())
            .skip_while(|ch| ch.is_whitespace())
            .take(7)
            .collect();
        if crate::vault_panel::is_command(&command) {
            self.insert(chars, cursor, text);
            return None;
        }
        self.prepared(chars, cursor, text, crate::large_paste::prepare(text))
    }

    fn prepared(
        &mut self,
        chars: &mut Vec<char>,
        cursor: &mut usize,
        original: &str,
        prepared: io::Result<String>,
    ) -> Option<String> {
        let start = *cursor;
        let text = prepared.as_deref().unwrap_or(original);
        self.insert(chars, cursor, text);
        // A saved attachment has its own visible path, even on a very long path.
        if text == original {
            if let Some(label) =
                super::paste_label(&chars[start..*cursor].iter().collect::<String>())
            {
                let i = self.0.partition_point(|(span, _)| span.start < start);
                self.0.insert(i, (start..*cursor, label));
            }
        }
        prepared.err().map(|error| {
            format!(
                "Paste kept inline; could not save attachment ({:?})",
                error.kind()
            )
        })
    }

    pub fn delete(&mut self, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        self.0.retain_mut(|(span, _)| {
            if span.start >= range.end {
                span.start -= range.len();
                span.end -= range.len();
                true
            } else {
                span.end <= range.start
            }
        });
    }

    /// Moving inside one paste reveals just that paste for editing.
    pub fn display<'a>(&self, chars: &'a [char], cursor: usize) -> (Cow<'a, [char]>, usize) {
        if self.0.is_empty() {
            return (Cow::Borrowed(chars), cursor);
        }
        let mut shown = Vec::new();
        let mut from = 0;
        let mut pos = cursor;
        for (span, label) in &self.0 {
            if span.start < cursor && cursor < span.end {
                continue;
            }
            shown.extend_from_slice(&chars[from..span.start]);
            shown.extend(label.chars());
            from = span.end;
            if from <= cursor {
                pos = shown.len() + (cursor - from);
            }
        }
        shown.extend_from_slice(&chars[from..]);
        (Cow::Owned(shown), pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_failure_keeps_full_text_and_reports_error_without_echoing_payload() {
        let mut spans = Pastes::default();
        let mut chars = vec!['前', '后'];
        let mut cursor = 1;
        let text = "x".repeat(32 * 1024 + 1);
        let warning = spans
            .prepared(
                &mut chars,
                &mut cursor,
                &text,
                Err(io::Error::other("private")),
            )
            .unwrap();
        assert!(warning.contains("kept inline"));
        assert!(!warning.contains("private"));
        assert_eq!(chars.iter().collect::<String>(), format!("前{text}后"));
        assert!(spans.display(&chars, cursor).0.len() < 100);
    }

    #[test]
    fn paste_attachment_path_is_not_replaced_by_a_fold() {
        let mut spans = Pastes::default();
        let mut chars = vec!['前', '后'];
        let mut cursor = 1;
        let path = format!("/data/{}/paste.txt", "x".repeat(200));
        assert!(spans
            .prepared(
                &mut chars,
                &mut cursor,
                &"中".repeat(12000),
                Ok(path.clone())
            )
            .is_none());
        assert_eq!(chars.iter().collect::<String>(), format!("前{path}后"));
        assert_eq!(&*spans.display(&chars, cursor).0, chars.as_slice());
    }
}
