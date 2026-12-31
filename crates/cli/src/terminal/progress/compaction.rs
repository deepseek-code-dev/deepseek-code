//! Context work takes precedence over rotating tips and ordinary hook labels.
use super::{clipped, human_duration, single_line};
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

const HANDOFF: &str = "Preparing model handoff: ";
const COMPACT: &str = "Compacting: ";
/// Work of one process, so [`hook_label`] never has to rank these two.
pub(crate) const NOTES: &str = "Writing handoff.md: ";
pub(crate) const IDLE: &str = "Compacting while idle: ";

pub(crate) fn hook_label<'a>(messages: impl Iterator<Item = &'a str>) -> Option<String> {
    let messages: Vec<_> = messages.map(single_line).collect();
    // An outer handoff can overlap the individual summary requests. Hook IDs
    // are random, so do not use their sort order to choose the visible stage.
    let handoff = messages
        .iter()
        .filter(|text| text.starts_with(HANDOFF))
        .max_by_key(|text| text.matches(" · ").count());
    let compact = messages.iter().find(|text| text.starts_with(COMPACT));
    match (handoff, compact) {
        (Some(route), Some(stage)) if !route.ends_with(&stage[COMPACT.len()..]) => {
            Some(format!("{route} · {}", &stage[COMPACT.len()..]))
        }
        (Some(route), _) => Some(route.clone()),
        (_, Some(stage)) => Some(stage.clone()),
        _ => (!messages.is_empty()).then(|| messages.join(" · ")),
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ContextWork<'a> {
    pub handoff: bool,
    /// The status text, and a short form for a narrow terminal.
    labels: (&'static str, &'static str),
    details: &'a str,
}

impl<'a> ContextWork<'a> {
    pub fn parse(message: &'a str) -> Option<Self> {
        let (details, labels) = [
            (HANDOFF, ("Preparing model handoff", "Handoff")),
            (COMPACT, ("Compacting context", "Compacting")),
            (NOTES, ("Writing handoff.md", "Handoff")),
            (IDLE, ("Compacting idle conversation", "Compacting")),
        ]
        .into_iter()
        .find_map(|(prefix, labels)| Some((message.strip_prefix(prefix)?, labels)))?;
        Some(Self {
            handoff: message.starts_with(HANDOFF),
            labels,
            details,
        })
    }

    pub fn status(self, glyph: &str, elapsed: Duration, width: usize) -> String {
        let (full, short) = self.labels;
        let time = human_duration(elapsed);
        let label = if full.width() + time.width() + glyph.width() + 5 <= width {
            full
        } else {
            short
        };
        clipped(&format!("{glyph} {label}… ({time})"), width)
    }

    /// Keep the current fragment and cancel key visible when rows are scarce.
    pub fn hints(self, width: usize, rows: usize, key: &str) -> Vec<String> {
        let mut parts = self.details.split(" · ").collect::<Vec<_>>();
        if rows == 1 {
            let cancel = format!(" · {key}");
            return vec![clipped(
                &format!(
                    "{}{cancel}",
                    clipped(parts.last().unwrap(), width.saturating_sub(cancel.width()))
                ),
                width,
            )];
        }
        if parts.len() >= rows {
            parts.drain(..parts.len() + 1 - rows);
        }
        let mut hints = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            let prefix = if index == 0 { "  ⎿  " } else { "     " };
            let prefix = if width < 20 { "" } else { prefix };
            hints.push(clipped(&format!("{prefix}{part}"), width));
        }
        let indent = if width >= 25 { "     " } else { "" };
        hints.push(clipped(&format!("{indent}{key} to cancel"), width));
        hints
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_keeps_route_fallback_and_stage_without_other_tips() {
        let route = "Preparing model handoff: gpt → kimi · quota exceeded · Fallback: kimi";
        for labels in [
            ["Compacting: fragment 1/2", route, "Other hook"],
            [route, "Other hook", "Compacting: fragment 1/2"],
        ] {
            let label = hook_label(labels.into_iter()).unwrap();
            let work = ContextWork::parse(&label).unwrap();
            assert_eq!(
                work.status("✢", Duration::from_secs(13), 60),
                "✢ Preparing model handoff… (13s)"
            );
            assert_eq!(
                work.hints(60, 5, "Esc"),
                [
                    "  ⎿  gpt → kimi",
                    "     quota exceeded",
                    "     Fallback: kimi",
                    "     fragment 1/2",
                    "     Esc to cancel",
                ]
            );
            assert_eq!(work.hints(18, 2, "Esc"), ["fragment 1/2", "Esc to cancel"]);
            assert_eq!(work.hints(18, 1, "Esc"), ["fragment 1/2 · Esc"]);
        }
    }

    #[test]
    fn notes_and_idle_work_name_themselves() {
        let notes = format!("{NOTES}gpt · 48 messages");
        let work = ContextWork::parse(&notes).unwrap();
        // Only a model handoff changes how a cancelled turn is reported.
        assert!(!work.handoff);
        let time = Duration::from_secs(12);
        assert_eq!(work.status("*", time, 60), "* Writing handoff.md… (12s)");
        assert_eq!(work.status("*", time, 20), "* Handoff… (12s)");
        assert_eq!(
            work.hints(60, 3, "Esc"),
            ["  ⎿  gpt", "     48 messages", "     Esc to cancel"]
        );
        let idle = ContextWork::parse(IDLE).unwrap();
        assert_eq!(
            idle.status("✢", time, 60),
            "✢ Compacting idle conversation… (12s)"
        );
    }

    #[test]
    fn segmented_progress_keeps_request_number_and_explains_the_split() {
        let label =
            "Compacting: Estimated input 180000 > safe budget 167184 · fragment 1/2 (request 1)";
        let work = ContextWork::parse(label).unwrap();
        assert_eq!(
            work.hints(65, 3, "Esc"),
            [
                "  ⎿  Estimated input 180000 > safe budget 167184",
                "     fragment 1/2 (request 1)",
                "     Esc to cancel",
            ]
        );
        assert_eq!(work.hints(34, 1, "Esc"), ["fragment 1/2 (request 1) · Esc"]);
    }

    #[test]
    fn ordinary_compaction_clips_to_cells_and_leaves_other_hooks_alone() {
        let msg = "Compacting: 模型 → kimi · merge layer 1 group 1/1";
        let work = ContextWork::parse(msg).unwrap();
        assert!(!work.handoff);
        for width in [1, 4, 13, 18, 24, 30, 80] {
            assert!(work.status("✢", Duration::from_secs(4), width).width() <= width);
            assert!(work
                .hints(width, 5, "Ctrl+C")
                .iter()
                .all(|s| s.width() <= width));
        }
        assert_eq!(
            hook_label(["Check A", "Check B"].into_iter()).unwrap(),
            "Check A · Check B"
        );
        assert!(ContextWork::parse("Preparing test").is_none());
    }
}
