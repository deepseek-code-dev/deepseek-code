//! Labels of the dcl footer and shortcuts; the theme is shared.
use crossterm::style::Color;
pub use deepseek_code_tui::style::*;

/// The footer's permission mode label, as in the reference CLI, e.g.
/// `⏵⏵ accept edits on (shift+tab to cycle)`; none for the default ask mode.
pub fn mode_indicator(mode: &str) -> Option<(String, Color)> {
    let red = Color::Rgb { r: 255, g: 107, b: 128 };
    let (symbol, title, color) = match mode {
        "accept-edits" => ("\u{23f5}\u{23f5}", "accept edits", Color::Rgb { r: 175, g: 135, b: 255 }),
        "plan" => ("\u{23f8}", "plan mode", Color::Rgb { r: 72, g: 150, b: 140 }),
        "bypass" if deepseek_code_core::permissions::full_access() => ("\u{23f5}\u{23f5}", "full access", red),
        "bypass" => ("\u{23f5}\u{23f5}", "bypass permissions", red),
        "dont-ask" => ("\u{23f5}\u{23f5}", "don't ask", red),
        "auto" => ("\u{23f5}\u{23f5}", "auto mode", Color::Yellow),
        "read-only" => (
            "\u{25a0}",
            "read-only \u{b7} directory missing",
            Color::Rgb { r: 175, g: 135, b: 255 },
        ),
        _ => return None,
    };
    if mode == "read-only" {
        return Some((format!("{symbol} {title}"), color));
    }
    Some((format!("{symbol} {title} on (shift+tab to cycle)"), color))
}

/// Shortcuts shown by `?` on an empty prompt, in the reference CLI's three
/// columns (filled top to bottom).
pub const SHORTCUTS: &[&str] = &[
    "! for shell mode",
    "/ for commands",
    "@ for file paths",
    "# to save a memory",
    "/btw for side question",
    "double tap esc to clear input",
    "shift + tab to cycle modes",
    "ctrl + o for transcript",
    "ctrl + t to toggle tasks",
    "\\ + enter for newline",
    "tab to accept suggestion",
    "ctrl + _ to undo",
    "ctrl + z to suspend",
    "ctrl + v to paste images",
    "alt + p to switch model",
    "ctrl + s to stash prompt",
    "ctrl + g to edit in $EDITOR",
    "ctrl + r to search history",
];

/// The `?` panel rows: SHORTCUTS in three columns at `width`.
pub fn shortcut_rows(width: usize) -> Vec<String> {
    let per_column = SHORTCUTS.len().div_ceil(3);
    let column = (width.saturating_sub(2) / 3).max(12);
    (0..per_column)
        .map(|row| {
            let mut line = String::from("  ");
            for index in (0..3).map(|col| col * per_column + row) {
                if let Some(text) = SHORTCUTS.get(index) {
                    line.push_str(&format!("{text:<column$}"));
                }
            }
            line.trim_end().to_owned()
        })
        .collect()
}

/// Compact permission label used by both idle and streaming status lines.
pub fn status_mode(mode: &str) -> &str {
    match mode {
        "accept-edits" => "accept edits on",
        "bypass" => "bypass",
        "plan" => "plan mode on",
        "dont-ask" => "don't ask on",
        "auto" => "auto",
        "read-only" => "read-only \u{b7} directory missing",
        _ => "ask permissions on",
    }
}
