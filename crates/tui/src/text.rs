//! Clipping and wrapping measured in terminal cells.
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn clipped(text: &str, width: usize) -> String {
    let printable: String = text.chars().filter(|c| !c.is_control()).collect();
    clip_cells(&printable, width).to_owned()
}

/// A prefix ending at a grapheme boundary, measured in terminal cells.
pub fn clip_cells(text: &str, width: usize) -> &str {
    if text.width() <= width {
        return text;
    }
    let mut cells = 0;
    let mut end = 0;
    for (start, grapheme) in text.grapheme_indices(true) {
        cells += grapheme.width();
        if cells > width {
            break;
        }
        end = start + grapheme.len();
    }
    &text[..end]
}

/// Display untrusted tool output as text, never terminal escape instructions.
pub fn wrap_detail(text: &str, width: usize) -> Vec<String> {
    let text: String = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
        .chars()
        .filter(|ch| !ch.is_control() || *ch == '\n')
        .collect();
    let mut lines = vec![String::new()];
    let mut cells = 0;
    for grapheme in text.graphemes(true) {
        if grapheme == "\n" {
            lines.push(String::new());
            cells = 0;
            continue;
        }
        let mut append = |part: &str| {
            let size = part.width();
            if cells > 0 && cells + size > width {
                lines.push(String::new());
                cells = 0;
            }
            lines.last_mut().unwrap().push_str(part);
            cells += size;
        };
        if grapheme.width() <= width {
            append(grapheme);
        } else {
            // Some Unicode graphemes contain arbitrarily many full-width
            // letters. Keep every scalar even when the cluster spans rows.
            for ch in grapheme.chars() {
                append(ch.encode_utf8(&mut [0; 4]));
            }
        }
    }
    lines
}

/// Wraps at spaces, and inside words longer than a row.
pub fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = vec![String::new()];
    for word in text.split_whitespace() {
        let row = rows.last_mut().unwrap();
        if !row.is_empty() && row.width() + 1 + word.width() <= width {
            row.push(' ');
            row.push_str(word);
        } else {
            if row.is_empty() {
                rows.pop();
            }
            rows.extend(wrap_detail(word, width));
        }
    }
    rows
}
