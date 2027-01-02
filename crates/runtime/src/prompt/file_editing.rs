use super::template::{Template, ToolGate};
use crate::tools::ToolDefinition;
use std::sync::LazyLock;

const PLACEHOLDER: &str = "{file_editing}";
const PREVIEW: &str = "use the file editing tools supplied with the request";
const PATCH: &str = "use ApplyPatch (Add File) to create and ApplyPatch (Update File) to update";
const PAIR: &str = "use Write to create and Read, then Edit to update";
const CREATE: &str = "use Write to create a file or, after reading it, replace its whole contents";
const UPDATE: &str = "use Read, then Edit to update an existing file";
const NONE: &str = "report the needed change if no file editing tool is available";
const VARIANTS: [&str; 6] = [PREVIEW, PATCH, PAIR, CREATE, UPDATE, NONE];

pub(crate) fn longest_instruction() -> &'static str {
    VARIANTS.into_iter().max_by_key(|s| s.len()).unwrap()
}

pub(crate) fn instruction(tools: &[ToolDefinition]) -> &'static str {
    let has = |name| tools.iter().any(|tool| tool.name == name);
    match (has("ApplyPatch"), has("Write"), has("Edit")) {
        (true, _, _) => PATCH,
        (_, true, true) => PAIR,
        (_, true, false) => CREATE,
        (_, false, true) => UPDATE,
        _ => NONE,
    }
}

pub(super) static CODE: LazyLock<Template> =
    LazyLock::new(|| Template::parse(include_str!("code.md").trim()));

/// The code section with a neutral editing text, and where that text is when
/// the section starts at byte `start` of the prompt.
pub(super) fn preview(tools: &ToolGate, start: usize) -> (String, Slot) {
    let text = CODE.render(tools);
    let at = text.find(PLACEHOLDER).expect("built-in file editing slot");
    (text.replacen(PLACEHOLDER, PREVIEW, 1), Slot(start + at))
}

/// Byte position in the host-owned code section, before any custom instructions.
/// Requests replace the neutral preview on a copy, never in the stored prompt.
#[derive(Clone, Copy)]
pub(crate) struct Slot(usize);

impl Slot {
    pub(crate) fn render(self, prompt: &mut String, tools: &[ToolDefinition]) {
        let range = self.0..self.0 + PREVIEW.len();
        if prompt.get(range.clone()) == Some(PREVIEW) {
            prompt.replace_range(range, instruction(tools));
        }
    }
}

/// Cache only an exact built-in section, whether from a preview or a real
/// request, and whichever tools it was written for.
pub(super) fn strip_code(text: &str) -> Option<&str> {
    CODE.strip(text, &|text, part| {
        let Some((before, after)) = part.split_once(PLACEHOLDER) else {
            return text.strip_prefix(part);
        };
        let rest = text.strip_prefix(before)?;
        VARIANTS
            .iter()
            .find_map(|variant| rest.strip_prefix(variant)?.strip_prefix(after))
    })
}
