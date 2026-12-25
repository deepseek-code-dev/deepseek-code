use super::*;

/// Completion entries shown at once.
pub(super) const MENU_ROWS: usize = 5;
pub(super) fn menu_page(heights: &[usize], selected: usize, budget: usize) -> (usize, usize) {
    if budget == 0 {
        return (0, 0);
    }
    let mut start = 0;
    let mut used = 0;
    for (index, height) in heights.iter().enumerate() {
        let height = (*height).min(budget);
        if used > 0 && used + height > budget {
            if index > selected {
                return (start, index);
            }
            start = index;
            used = 0;
        }
        used += height;
    }
    (start, heights.len())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextStyle {
    /// A permission mode label in its own colour.
    Colored(crossterm::style::Color),
    Accent,
    Success,
    Border,
    Plain,
    Muted,
    Selected,
}
pub(crate) type DisplayLine = (String, TextStyle);

#[derive(Clone, Copy, Debug)]
pub(crate) struct HitTarget {
    pub(crate) row: usize,
    pub(super) start: usize,
    pub(super) end: usize,
}
impl HitTarget {
    pub(crate) fn contains(self, row: usize, column: usize) -> bool {
        row == self.row && column >= self.start && column < self.end
    }
}
#[derive(Default)]
pub(crate) struct DetailsPanel {
    pub(super) entries: Vec<(String, String)>,
    pub(crate) expanded: bool,
    pub(super) scroll: usize,
    pub(super) cached_width: usize,
    pub(super) wrapped: Vec<String>,
}
pub(crate) struct PanelFrame {
    pub(crate) lines: Vec<DisplayLine>,
    pub(crate) toggle: Option<HitTarget>,
    pub(crate) viewport: usize,
}
impl DetailsPanel {
    pub(crate) fn update_entries(&mut self, entries: Vec<(String, String)>) {
        self.entries = entries;
        self.cached_width = 0;
        self.wrapped.clear();
    }

    /// Append streamed detail without cloning unrelated tool output. Wrapping
    /// remains lazy and happens at most once when the next expanded frame draws.
    pub(crate) fn append_body(&mut self, index: usize, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some((_, body)) = self.entries.get_mut(index) {
            body.push_str(text);
            self.cached_width = 0;
            self.wrapped.clear();
        }
    }

    pub(crate) fn toggle(&mut self) {
        if !self.entries.is_empty() {
            self.expanded = !self.expanded;
        }
    }
    pub(crate) fn scroll_by(&mut self, amount: isize, viewport: usize) {
        if self.expanded {
            self.scroll = self
                .scroll
                .saturating_add_signed(amount)
                .min(self.wrapped.len().saturating_sub(viewport.max(1)));
        }
    }
    pub(crate) fn render(&mut self, width: usize, budget: usize) -> PanelFrame {
        let mut frame = PanelFrame {
            lines: Vec::new(),
            toggle: None,
            viewport: 0,
        };
        if self.entries.is_empty() || budget == 0 {
            return frame;
        }
        let entry_label = if self.entries.len() == 1 {
            "entry"
        } else {
            "entries"
        };
        if !self.expanded || budget < 3 {
            return frame;
        }
        if self.cached_width != width || self.wrapped.is_empty() {
            self.wrapped.clear();
            for (title, body) in &self.entries {
                self.wrapped.extend(wrap_detail(title, width));
                self.wrapped.extend(wrap_detail(body, width));
                self.wrapped.push(String::new());
            }
            self.cached_width = width;
        }
        frame.viewport = budget.saturating_sub(2).min(self.wrapped.len()).max(1);
        self.scroll = self
            .scroll
            .min(self.wrapped.len().saturating_sub(frame.viewport));
        frame.lines.push((
            clipped(
                &format!(
                    "Details \u{00b7} {} {entry_label} \u{00b7} lines {}-{} / {}",
                    self.entries.len(),
                    self.scroll + 1,
                    (self.scroll + frame.viewport).min(self.wrapped.len()),
                    self.wrapped.len()
                ),
                width,
            ),
            TextStyle::Muted,
        ));
        frame.lines.extend(
            self.wrapped
                .iter()
                .skip(self.scroll)
                .take(frame.viewport)
                .map(|line| (line.clone(), TextStyle::Plain)),
        );
        let label = clipped("Show less (Ctrl+O) \u{00b7} PgUp/PgDn scroll", width);
        frame.toggle = Some(HitTarget {
            row: frame.lines.len(),
            start: 0,
            end: "Show less (Ctrl+O)".len().min(width),
        });
        frame.lines.push((label, TextStyle::Selected));
        frame
    }
}
