use super::*;

pub(super) struct Choice {
    /// What is being approved, drawn in the frame and erased once answered,
    /// as in the reference CLI.
    pub(super) preview: Vec<change_view::Line>,
    pub(super) expanded: bool,
    pub(super) preview_offset: usize,
    pub(super) question: String,
    pub(super) options: Vec<String>,
    pub(super) selected: usize,
    /// Text typed after Tab on Yes or No, sent with the answer.
    pub(super) amend: Option<String>,
    /// A plan review: the last choice takes typed changes, and the footer
    /// names the plan file instead of the key hint.
    pub(super) plan_footer: Option<String>,
    /// An AskUserQuestion menu: each option's preview, shown while it is
    /// selected; the last option takes a typed answer.
    pub(super) option_previews: Option<Vec<Vec<change_view::Line>>>,
    /// A multiSelect question: which options are checked.
    pub(super) checked: Option<Vec<bool>>,
}
impl Choice {
    pub(super) fn free_answer(&self) -> bool {
        self.option_previews.is_some() && self.selected + 1 == self.options.len()
    }

    /// A paste into the free-text option is data, never a sequence of menu keys.
    pub(super) fn paste_answer(&mut self, text: &str) -> bool {
        if !self.free_answer() {
            return false;
        }
        // tmux paste-buffer sends CR even for a bracketed multiline paste.
        let answer = self.amend.get_or_insert_with(String::new);
        if text.contains('\r') {
            answer.push_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
        } else {
            answer.push_str(text);
        }
        true
    }

    pub(super) fn command_preview(&self) -> bool {
        self.preview.first().is_some_and(|line| matches!(change_view::plain(std::slice::from_ref(line)).trim(), "Bash command" | "PowerShell command" | "Python code" | "Node code"))
    }
    pub(super) fn click_preview(&mut self, row: usize, total: usize) -> bool {
        if !self.command_preview() || row < 3 || row >= total.saturating_sub(self.options.len() + 2) {
            return false;
        }
        self.expanded = !self.expanded;
        self.preview_offset = 0;
        true
    }
    pub(super) fn preview_rows(&self, width: usize, color: bool) -> Vec<String> {
        self.preview.iter().flat_map(|line| {
            let text = change_view::render(line, if self.expanded { usize::MAX } else { width }, color);
            if self.expanded { crate::terminal::markdown::wrap_styled(&text, "", "", width.max(1)) } else { vec![text] }
        }).collect()
    }
    pub(super) fn preview_room(&self, height: usize) -> usize {
        height.saturating_sub(3 + self.options.len() + 4).max(1)
    }
    pub(super) fn scroll_preview(&mut self, up: bool, width: usize, height: usize) {
        let end = self.preview_rows(width, false).len().saturating_sub(self.preview_room(height));
        let current = self.preview_offset.min(end);
        self.preview_offset = if up { current.saturating_sub(1) } else { current.saturating_add(1).min(end) };
    }

    pub(super) fn amendable(&self) -> bool {
        if self.plan_footer.is_some() || self.option_previews.is_some() {
            return self.selected + 1 == self.options.len();
        }
        self.selected == 0 || self.selected + 1 == self.options.len()
    }
    /// An option's label; while amending, `Yes, use -5 instead` or the
    /// reference CLI's placeholder.
    pub(super) fn label(&self, index: usize) -> String {
        let option = terminal_text(&self.options[index]);
        match &self.amend {
            Some(text) if index == self.selected && (self.plan_footer.is_some() || self.option_previews.is_some()) => {
                if text.is_empty() { option } else { terminal_text(text) }
            }
            Some(text) if index == self.selected => {
                let (word, placeholder) = if index == 0 {
                    ("Yes", "and tell DeepSeek Code what to do next")
                } else {
                    ("No", "and tell DeepSeek Code what to do differently")
                };
                format!("{word}, {}", if text.is_empty() { placeholder.to_owned() } else { terminal_text(text) })
            }
            _ => match &self.checked {
                // The typed-answer entry has no box.
                Some(checked) if index + 1 < self.options.len() => format!("[{}] {option}", if checked[index] { "x" } else { " " }),
                _ => option,
            },
        }
    }
}

impl State {
    /// Menu keys: arrows move, a number or Enter answers. Esc and Ctrl+C
    /// fall through and interrupt the turn as everywhere else.
    pub(super) fn choice_key(&mut self, mut key: crossterm::event::KeyEvent) -> bool {
        let Some(choice) = self.choice.as_mut() else {
            return false;
        };
        if crate::keybindings::is_cycle_permission(key) {
            key.code = KeyCode::BackTab;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let count = choice.options.len();
        let plan = choice.plan_footer.is_some();
        if choice.free_answer() {
            if crate::images::is_image_paste_key(key)
                || (key.code == KeyCode::Insert && key.modifiers == KeyModifiers::SHIFT)
            {
                if let Some(text) = crate::images::answer_clipboard() {
                    choice.paste_answer(&text);
                }
                return true;
            }
            if key.code == KeyCode::Char('/') && key.modifiers == KeyModifiers::SHIFT {
                key.code = KeyCode::Char('?');
            }
        }
        if plan && control && key.code == KeyCode::Char('g') {
            // ctrl+g: the caller opens the plan file in an editor.
            if let Some(answer) = self.answer.take() {
                let _ = answer.send("edit".into());
            }
            self.choice = None;
            self.restore_draft();
            return true;
        }
        if let Some(text) = choice.amend.as_mut() {
            // As in the reference CLI, Tab on Yes or No turns the option into a
            // text field; the note goes to the model with the answer.
            match key.code {
                KeyCode::Char('c' | 'o' | 'b' | 'l') if control => return false,
                // A plan's typed changes: shift+tab approves with them as a note.
                KeyCode::BackTab if plan && !text.trim().is_empty() => {
                    let note = text.trim().to_owned();
                    if let Some(answer) = self.answer.take() {
                        let _ = answer.send(format!("2\n{note}"));
                    }
                    self.choice = None;
                    self.restore_draft();
                }
                KeyCode::Enter
                    if (plan || choice.option_previews.is_some()) && text.trim().is_empty() => {}
                KeyCode::Esc | KeyCode::Tab => choice.amend = None,
                KeyCode::Enter => self.answer_choice(),
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char(ch) if !control => text.push(ch),
                KeyCode::Up => {
                    choice.amend = None;
                    choice.selected = (choice.selected + count - 1) % count;
                }
                KeyCode::Down => {
                    choice.amend = None;
                    choice.selected = (choice.selected + 1) % count;
                }
                _ => {}
            }
            return true;
        }
        let question = choice.option_previews.is_some();
        // A plain permission prompt does not take typing as an answer: text
        // typed while it is open is kept for the input box afterwards. Once
        // anything is buffered, only arrows, Backspace, Esc and Ctrl act;
        // Esc moves the text out of the way so the prompt can be answered.
        let plain = !plan && !question && choice.checked.is_none() && choice.amend.is_none();
        if plain {
            if control {
                // Ctrl combinations keep their meaning; c/o/b/l reach the turn.
                return !matches!(key.code, KeyCode::Char('c' | 'o' | 'b' | 'l'));
            }
            let alt = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
            if !self.typeahead.is_empty() {
                match key.code {
                    KeyCode::Up => choice.selected = (choice.selected + count - 1) % count,
                    KeyCode::Down => choice.selected = (choice.selected + 1) % count,
                    KeyCode::Esc => {
                        self.kept.push_str(&self.typeahead);
                        self.typeahead.clear();
                    }
                    KeyCode::Backspace => {
                        self.typeahead.pop();
                    }
                    KeyCode::Char(ch) if !alt && !ch.is_control() => self.typeahead.push(ch),
                    // Enter and everything else leave the prompt alone.
                    _ => {}
                }
                return true;
            }
            match key.code {
                KeyCode::Up => {
                    choice.selected = (choice.selected + count - 1) % count;
                    return true;
                }
                KeyCode::Down => {
                    choice.selected = (choice.selected + 1) % count;
                    return true;
                }
                KeyCode::Enter => {
                    self.answer_choice();
                    return true;
                }
                KeyCode::Esc => {
                    choice.selected = count - 1;
                    self.answer_choice();
                    return true;
                }
                KeyCode::Char(ch @ '1'..='9') if !alt => {
                    let index = ch as usize - '1' as usize;
                    if index < count {
                        choice.selected = index;
                        self.answer_choice();
                    }
                    return true;
                }
                // Any other printable character starts the typeahead, so a
                // command typed during the prompt does not answer it.
                KeyCode::Char(ch) if !alt && !ch.is_control() => {
                    self.typeahead.push(ch);
                    return true;
                }
                _ => {}
            }
        }
        // The number of the free-text row enters the editor, never submits
        // its number as an answer. Once focused, digits are ordinary text.
        if question
            && !control
            && !choice.free_answer()
            && matches!(key.code, KeyCode::Char(ch @ '1'..='9') if ch as usize - '0' as usize == count)
        {
            choice.selected = count - 1;
            choice.amend = Some(String::new());
            return true;
        }
        // multiSelect: space or a number toggles an option, enter submits.
        if let Some(checked) = choice.checked.as_mut().filter(|_| !control && choice.selected + 1 < count) {
            match key.code {
                KeyCode::Char(' ') => {
                    checked[choice.selected] = !checked[choice.selected];
                    return true;
                }
                KeyCode::Char(ch @ '1'..='9') if (ch as usize - '1' as usize) + 1 < count => {
                    let index = ch as usize - '1' as usize;
                    checked[index] = !checked[index];
                    choice.selected = index;
                    return true;
                }
                KeyCode::Enter => {
                    self.answer_choice();
                    return true;
                }
                _ => {}
            }
        }
        if (plan || question) && choice.selected + 1 == count && !control {
            // The last choice of a plan or question is a text field: typing starts it.
            if let KeyCode::Char(ch) = key.code {
                choice.amend = Some(ch.to_string());
                return true;
            }
            if key.code == KeyCode::Enter {
                return true;
            }
        }
        match key.code {
            // shift+tab picks the choice labelled with it, such as "allow all
            // edits during this session (shift+tab)".
            KeyCode::BackTab => {
                if let Some(index) = choice.options.iter().position(|option| option.contains("(shift+tab)")) {
                    choice.selected = index;
                    self.answer_choice();
                }
            }
            // A rejected plan stops the turn, as in the reference CLI; a
            // dismissed question tells the model there is no answer.
            KeyCode::Esc if plan || question => {
                if let Some(answer) = self.answer.take() {
                    let _ = answer.send("esc".into());
                }
                self.choice = None;
                self.restore_draft();
            }
            // As in the reference CLI, Esc cancels the call: a bare No, which
            // also stops the turn.
            KeyCode::Esc => {
                choice.selected = count - 1;
                self.answer_choice();
            }
            KeyCode::Char('c' | 'o' | 'b' | 'l') if control => return false,
            KeyCode::Up | KeyCode::Char('k') if !plain => choice.selected = (choice.selected + count - 1) % count,
            KeyCode::Down | KeyCode::Char('j') if !plain => choice.selected = (choice.selected + 1) % count,
            KeyCode::Tab => {
                if choice.amendable() {
                    choice.amend = Some(String::new());
                }
            }
            KeyCode::Char(ch @ '1'..='9') if !control => {
                let index = ch as usize - '1' as usize;
                if index < count {
                    choice.selected = index;
                    self.answer_choice();
                }
            }
            KeyCode::Enter => self.answer_choice(),
            _ => {}
        }
        true
    }
    pub(super) fn answer_choice(&mut self) {
        let Some(choice) = self.choice.take() else {
            return;
        };
        if let Some(answer) = self.answer.take() {
            // multiSelect: `m:` and the checked numbers, then any typed answer.
            let number = match &choice.checked {
                Some(checked) => format!("m:{}", checked.iter().enumerate().filter(|(_, on)| **on).map(|(index, _)| (index + 1).to_string()).collect::<Vec<_>>().join(",")),
                None => (choice.selected + 1).to_string(),
            };
            let _ = answer.send(match choice.amend.as_deref().map(str::trim) {
                Some(note) if !note.is_empty() => format!("{number}\n{note}"),
                _ => number,
            });
        }
        self.restore_draft();
    }
}

/// The frame below the activity line while a menu question is pending:
/// the question, `❯ 1. Yes` style options and a key hint. Returns the rows,
/// the selected row counted from the end and the cursor column.
pub(super) fn choice_lines(choice: &Choice, kept: &str, typeahead: &str, status: &str, mode: &str, width: usize, height: usize) -> (Vec<String>, usize, usize) {
    use crossterm::style::{Attribute, ResetColor, SetAttribute, SetForegroundColor};
    let color = std::env::var_os("NO_COLOR").is_none();
    let paint = |text: String, fg: crossterm::style::Color| {
        if color { format!("{}{text}{}", SetForegroundColor(fg), ResetColor) } else { text }
    };
    let rule = paint("\u{2500}".repeat(width), crate::terminal::style::border());
    let mut rows = vec![
        String::new(),
        status.to_owned(),
        rule,
    ];
    // The preview fits above the question; an edit's full diff is printed when
    // the call finishes.
    let typed = !kept.is_empty() || !typeahead.is_empty();
    let mut room = height.saturating_sub(
        rows.len()
            + choice.options.len()
            + 3
            + usize::from(choice.plan_footer.is_some())
            + usize::from(typed),
    );
    // Spend spare preview rows on long questions and options first, keeping
    // at least one row per option and the end of the edited answer visible.
    let mut fit = |text: String, editing: bool| {
        if choice.option_previews.is_none() {
            return vec![clip(&text, width)];
        }
        let mut lines: Vec<_> = text
            .split("\r\n")
            .flat_map(|line| crate::terminal::tool_view::wrap_call(line, width))
            .collect();
        let count = lines.len().min(room + 1);
        room -= count - 1;
        if editing {
            lines.drain(..lines.len() - count);
        } else {
            lines.truncate(count);
        }
        lines
    };
    let question = fit(format!(" {}", terminal_text(&choice.question)), false);
    let options: Vec<_> = (0..choice.options.len())
        .map(|index| {
            let selected = index == choice.selected;
            let mark = if selected { "❯" } else { " " };
            let text = format!(" {mark} {}. {}", index + 1, choice.label(index));
            fit(text, selected && choice.amend.is_some())
        })
        .collect();
    // A question shows the selected option's preview, as in the reference CLI.
    let preview = match &choice.option_previews {
        Some(previews) => previews.get(choice.selected).map(Vec::as_slice).unwrap_or_default(),
        None => choice.preview.as_slice(),
    };
    if choice.command_preview() {
        let rendered = choice.preview_rows(width, color);
        let available = choice.preview_room(height);
        let start = choice.preview_offset.min(rendered.len().saturating_sub(available));
        rows.extend(rendered.into_iter().skip(start).take(available));
        let hint = if choice.expanded { " Click command to collapse; wheel scrolls 1 line" } else { " Click command to show full command" };
        rows.push(paint(clip(hint, width), crate::terminal::style::muted()));
    } else {
    let shown = if preview.len() > room { room.saturating_sub(1) } else { preview.len() };
    for line in &preview[..shown] {
        rows.push(change_view::render(line, width, color));
    }
    if room > 0 && shown < preview.len() {
        rows.push(paint(clip(&format!(" \u{2026} {} more lines", preview.len() - shown), width), crate::terminal::style::muted()));
    }
    }
    for line in question {
        rows.push(if color {
            format!(
                "{}{line}{}",
                SetAttribute(Attribute::Bold),
                SetAttribute(Attribute::Reset)
            )
        } else {
            line
        });
    }
    let (mut cursor_row, mut column) = (rows.len(), 1);
    for (index, lines) in options.into_iter().enumerate() {
        if index == choice.selected {
            cursor_row = rows.len();
            if choice.amend.as_ref().is_some_and(|text| !text.is_empty()) {
                cursor_row += lines.len() - 1;
                column = lines.last().unwrap().width().min(width);
            }
        }
        for text in lines {
            rows.push(if index == choice.selected {
                paint(text, crate::terminal::style::accent())
            } else {
                text
            });
        }
    }
    if !typeahead.is_empty() {
        let text = format!(" Typed ahead: {} \u{b7} Esc keeps it and returns to the choices", terminal_text(&format!("{kept}{typeahead}")));
        rows.push(paint(clip(&text, width), crate::terminal::style::muted()));
    } else if !kept.is_empty() {
        let text = format!(" Kept for the input: {} \u{b7} answer the prompt as usual", terminal_text(kept));
        rows.push(paint(clip(&text, width), crate::terminal::style::muted()));
    }
    if choice.plan_footer.is_some() {
        rows.push(paint(clip("      shift+tab to approve with this feedback", width), crate::terminal::style::muted()));
    }
    let hint = if let Some(footer) = &choice.plan_footer {
        footer.clone()
    } else if choice.amend.is_some() {
        "enter confirm \u{b7} esc to cancel amend".to_owned()
    } else if choice.checked.is_some() {
        mode.replace("esc to interrupt", "\u{2191}\u{2193} select \u{b7} space to toggle \u{b7} enter to submit \u{b7} esc to cancel")
    } else if choice.option_previews.is_some() {
        let last = if choice.amendable() { " \u{b7} tab to type" } else { "" };
        mode.replace("esc to interrupt", &format!("\u{2191}\u{2193} select \u{b7} enter confirm{last} \u{b7} esc to cancel"))
    } else if choice.amendable() {
        mode.replace("esc to interrupt", "\u{2191}\u{2193} select \u{b7} enter confirm \u{b7} tab to amend \u{b7} esc to cancel")
    } else {
        mode.replace("esc to interrupt", "\u{2191}\u{2193} select \u{b7} enter confirm \u{b7} esc to cancel")
    };
    rows.push(paint(clip(&format!(" {hint}"), width), crate::terminal::style::muted()));
    let selected = rows.len() - cursor_row;
    (rows, selected, column)
}
