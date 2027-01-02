//! Tells "found nothing" apart from a failed command. `grep`, `which` or `diff`
//! at the end of a script set a nonzero status although everything ran.
use super::BrushExtensions;
use brush_core::parser::ast::{
    Command, CommandPrefixOrSuffixItem, IoFileRedirectTarget, IoRedirect, SimpleCommand,
};
use brush_core::Shell;

const NO_MATCH: &str = "no match";
const DIFFERENT: &str = "the files differ";
const UNREADABLE: &str = "a path is missing or unreadable; the command discarded the message";

/// Why the script's last pipeline ended with a nonzero status, when that is a
/// result rather than a failure.
pub(super) fn reason(shell: &Shell<BrushExtensions>) -> Option<&'static str> {
    if shell.process_launcher().vault_failure.get().is_some() {
        return None;
    }
    let (pipeline, statuses) = shell
        .last_failed_pipeline()
        .filter(|(pipeline, _)| !pipeline.bang)?;
    let mut reason = None;
    for (command, status) in pipeline.seq.iter().zip(statuses) {
        // 141: a later stage such as `head` closed the pipe.
        if !matches!(status, 0 | 141) {
            reason = Some(stage(command, *status)?);
        }
    }
    reason
}

/// Names the command at which `set -e` ended the script. It often is a search
/// without matches, and Bash says nothing about the rest that did not run.
pub(super) fn stopped(shell: &Shell<BrushExtensions>, script: &str) -> Option<String> {
    if !shell.options().exit_on_nonzero_command_exit
        || shell.process_launcher().vault_failure.get().is_some()
    {
        return None;
    }
    let (pipeline, statuses) = shell.last_failed_pipeline()?;
    if let Some(Command::Simple(command)) = pipeline.seq.first() {
        let name = command
            .word_or_name
            .as_ref()
            .map(|name| name.value.as_str());
        if matches!(name, Some("exit" | "exec" | "return" | "eval")) {
            return None;
        }
    }
    let stages: Vec<_> = pipeline
        .seq
        .iter()
        .map(|stage| {
            let text = stage.to_string();
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        })
        .collect();
    let text = stages.join(" | ");
    // Nothing was left to run.
    let plain = |text: &str| text.split_whitespace().collect::<String>();
    if plain(script).ends_with(&plain(&text)) {
        return None;
    }
    let status = statuses.iter().rev().find(|status| **status != 0)?;
    let mut shown: String = text.chars().take(160).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    let why = reason(shell).map_or(String::new(), |reason| format!(", {reason}"));
    Some(format!(
        "set -e ended the script at this command (exit {status}{why}); any later ones did not run: {shown}"
    ))
}

/// Option of `dcl brush` that makes it report a reason through its exit code.
pub(in crate::tools) const REPORT: &str = "report-results";
/// Exit codes of such a process, and what they stand for.
const REPORTED: [(i32, i32, &str); 4] = [
    (231, 1, NO_MATCH),
    (232, 1, DIFFERENT),
    (233, 1, UNREADABLE),
    (234, 2, UNREADABLE),
];

pub(super) fn encode(code: i32, reason: Option<&str>) -> i32 {
    REPORTED
        .iter()
        .find(|(_, status, text)| *status == code && Some(*text) == reason)
        .map_or(code, |(reported, ..)| *reported)
}

/// The script's own exit code, and why it is not a failure.
pub(in crate::tools) fn decode(code: i32) -> Option<(i32, &'static str)> {
    let (_, status, reason) = REPORTED.iter().find(|(reported, ..)| *reported == code)?;
    Some((*status, reason))
}

/// Only known Brush outcomes may be copied from a stored task into a notification.
pub(in crate::tools) fn explanation(code: i64, reason: &str) -> Option<&'static str> {
    let (_, _, reason) = REPORTED
        .iter()
        .find(|(_, status, text)| i64::from(*status) == code && *text == reason)?;
    Some(if *reason == UNREADABLE {
        "a path is missing or unreadable; errors were suppressed and results may be incomplete"
    } else {
        reason
    })
}

fn stage(command: &Command, status: u8) -> Option<&'static str> {
    let Command::Simple(command) = command else {
        return None;
    };
    let mut name = command.word_or_name.as_ref()?.value.as_str();
    // `timeout 10 rg …` passes the status on; its own failures use other ones.
    if name == "timeout" && !first_argument(command)?.starts_with('-') {
        name = arguments(command).nth(1)?;
    }
    let name = name.rsplit('/').next()?;
    match (name, status) {
        ("grep" | "egrep" | "fgrep" | "zgrep" | "rg" | "which", 1) => Some(NO_MATCH),
        ("command", 1) if first_argument(command) == Some("-v") => Some(NO_MATCH),
        ("diff" | "cmp", 1) => Some(DIFFERENT),
        (
            "ls" | "cat" | "head" | "tail" | "find" | "stat" | "grep" | "egrep" | "fgrep" | "rg",
            1 | 2,
        ) if discards_errors(command) => Some(UNREADABLE),
        _ => None,
    }
}

fn first_argument(command: &SimpleCommand) -> Option<&str> {
    arguments(command).next()
}

fn arguments(command: &SimpleCommand) -> impl Iterator<Item = &str> {
    let items = command.suffix.iter().flat_map(|suffix| &suffix.0);
    items.filter_map(|item| match item {
        CommandPrefixOrSuffixItem::Word(word) => Some(word.value.as_str()),
        _ => None,
    })
}

fn discards_errors(command: &SimpleCommand) -> bool {
    let prefix = command.prefix.iter().flat_map(|prefix| &prefix.0);
    let suffix = command.suffix.iter().flat_map(|suffix| &suffix.0);
    prefix.chain(suffix).any(|item| match item {
        CommandPrefixOrSuffixItem::IoRedirect(IoRedirect::File(
            Some(2),
            _,
            IoFileRedirectTarget::Filename(path),
        )) => path.value == "/dev/null",
        CommandPrefixOrSuffixItem::IoRedirect(IoRedirect::OutputAndError(path, _)) => {
            path.value == "/dev/null"
        }
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::brush_shell::execute;
    use std::time::Duration;

    #[tokio::test]
    async fn a_script_that_set_e_ends_says_where() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        for (command, expected) in [
            (
                "set -euo pipefail; grep nothing a.txt | head -5; echo later",
                Some(
                    "(exit 1, no match); any later ones did not run: grep nothing a.txt | head -5",
                ),
            ),
            (
                "set -e\nfor f in a.txt; do\n  false\n  echo $f\ndone\necho later",
                Some("(exit 1); any later ones did not run: false"),
            ),
            // A subshell keeps its commands to itself.
            ("set -e; (exit 3); echo later", None),
            // The script's own choice, or nothing was left to run.
            ("set -e; grep nothing a.txt || exit 4; echo later", None),
            ("set -e; echo first; grep nothing a.txt", None),
            ("set -e; echo first", None),
            ("false; exit 1", None),
        ] {
            let out = execute(command, dir.path(), Duration::from_secs(20), None)
                .await
                .unwrap();
            match expected {
                Some(text) => assert!(out.stderr.contains(text), "{command}: {}", out.stderr),
                None => assert_eq!(out.stderr, "", "{command}"),
            }
        }
    }

    #[tokio::test]
    async fn only_an_empty_search_at_the_end_is_a_result() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "two\n").unwrap();
        for (command, expected) in [
            ("grep nothing a.txt", Some(NO_MATCH)),
            ("cat a.txt; grep nothing a.txt | head -5", Some(NO_MATCH)),
            ("cd . && rg nothing a.txt", Some(NO_MATCH)),
            (
                "grep one a.txt\ngrep -q nothing a.txt && echo found",
                Some(NO_MATCH),
            ),
            ("cat a.txt; which no-such-program-here", Some(NO_MATCH)),
            #[cfg(target_os = "linux")]
            ("timeout 5 grep nothing a.txt", Some(NO_MATCH)),
            #[cfg(target_os = "linux")]
            ("timeout 5 false", None),
            ("diff a.txt b.txt", Some(DIFFERENT)),
            ("cat a.txt; ls missing 2>/dev/null", Some(UNREADABLE)),
            ("find missing 2>/dev/null", Some(UNREADABLE)),
            ("test -f a.txt && grep nothing a.txt", Some(NO_MATCH)),
            (
                "for f in a.txt b.txt; do grep nothing $f; done",
                Some(NO_MATCH),
            ),
            ("{ grep nothing a.txt | sort; }", Some(NO_MATCH)),
            ("for f in a.txt; do grep nothing $f | false; done", None),
            ("{ grep nothing a.txt; ((0)); }", None),
            ("grep nothing a.txt; { ((0)); }", None),
            // Another command failed, or may have.
            ("ls missing", None),
            ("cat missing | grep one", None),
            ("cd missing && grep one a.txt", None),
            ("test -f missing && grep one a.txt", None),
            ("false", None),
            ("(exit 1) | grep one", None),
            ("grep nothing a.txt; false", None),
            ("grep nothing a.txt; exit 1", None),
            ("grep nothing a.txt; true", None),
            ("grep one a.txt", None),
            ("grep -E '(' a.txt", None),
        ] {
            let out = execute(command, dir.path(), Duration::from_secs(10), None)
                .await
                .unwrap();
            assert_eq!(out.no_failure, expected, "{command}: {out:?}");
            assert_eq!(
                out.succeeded(),
                out.exit_code == 0 || expected.is_some(),
                "{command}"
            );
        }
    }
}
