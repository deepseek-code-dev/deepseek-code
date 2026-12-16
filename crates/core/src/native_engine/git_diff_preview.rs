//! Keep file and hunk headings visible when a single head/tail cut would hide changes.
use super::command_output_summary::SourceSpans;
use crate::performance::preview_with_ranges;
use std::ops::Range;

pub(super) fn preview(text: &str, budget: usize) -> Option<(String, SourceSpans)> {
    if text.len() <= budget || !text.contains("diff --git ") {
        return None;
    }
    let mut headings = Vec::new();
    let mut hunks = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let range = offset..offset + line.len();
        offset = range.end;
        if line.starts_with("diff --git ")
            && [
                "index ",
                "new file mode ",
                "deleted file mode ",
                "old mode ",
                "similarity index ",
                "dissimilarity index ",
                "--- ",
            ]
            .iter()
            .any(|prefix| text[offset..].starts_with(prefix))
        {
            headings.push(range);
        } else if !headings.is_empty() && line.starts_with("@@ -") && line.contains(" @@") {
            hunks.push(range);
        }
    }
    let first = headings.first()?.start;
    let mut view = format!(
        "[Git diff preview: {} file sections, {} hunks. Read omitted changes in the saved output.]\n",
        headings.len(), hunks.len()
    );
    let mut spans = SourceSpans::new();
    let room = budget.checked_sub(view.len())?;
    // Reserve every file header before spending any space on hunk headers or bodies.
    let headers = headings.iter().map(Range::len).sum::<usize>();
    if headers > room {
        for (i, file) in headings.iter().enumerate() {
            let note = format!("[{} more file sections omitted]\n", headings.len() - i);
            if view.len() + file.len() + note.len() > budget {
                if view.len() + note.len() > budget {
                    return None;
                }
                view.push_str(&note);
                break;
            }
            append(&mut view, &mut spans, text, file.clone(), file.len());
        }
        return Some((view, spans));
    }
    let prelude = (room / 4).min(room - headers);
    append(&mut view, &mut spans, text, 0..first, prelude);
    let hunk_bytes = hunks.iter().map(Range::len).sum::<usize>();
    let mut remaining = budget - view.len() - headers;
    if hunk_bytes <= remaining / 2 {
        remaining -= hunk_bytes;
        headings.extend(hunks);
        headings.sort_unstable_by_key(|r| r.start);
    }
    for (i, heading) in headings.iter().enumerate() {
        append(&mut view, &mut spans, text, heading.clone(), heading.len());
        let end = headings.get(i + 1).map_or(text.len(), |next| next.start);
        let share = remaining / (headings.len() - i);
        let before = view.len();
        append(&mut view, &mut spans, text, heading.end..end, share);
        remaining -= view.len() - before;
    }
    Some((view, spans))
}

// Map only verbatim bytes back to stdout for omitted-line counts and diagnostics.
fn append(
    view: &mut String,
    spans: &mut SourceSpans,
    text: &str,
    range: Range<usize>,
    limit: usize,
) {
    if range.is_empty() {
        return;
    }
    if range.len() <= limit {
        spans.push((range.clone(), view.len()));
        view.push_str(&text[range]);
        return;
    }
    let (part, kept) = preview_with_ranges(&text[range.clone()], limit);
    if kept.kept() == 0 {
        return;
    }
    for (r, at) in kept.parts() {
        if !r.is_empty() {
            spans.push((range.start + r.start..range.start + r.end, view.len() + at));
        }
    }
    view.push_str(&part);
}
