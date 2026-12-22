use std::collections::{HashMap, HashSet};
use std::fmt::Write;

/// The caller supplies complete, visible snapshots in chronological order.
/// Comparing with the latest (not their union) keeps A -> B -> A visible.
pub(super) fn compact(command: &str, stdout: &str, previous: &[&str]) -> Option<String> {
    if !simple_diff(command) {
        return None;
    }
    let before = parse(previous.last()?)?;
    let after = parse(stdout)?;
    let mut old: HashMap<_, _> = before.iter().map(|h| (h.key(), h)).collect();
    let mut omitted = 0;
    let mut shown = String::new();
    let mut last_file = None;
    for hunk in &after {
        if let Some(prior) = old.remove(&hunk.key()) {
            if prior.mode != hunk.mode {
                return None;
            }
            if prior.text == hunk.text {
                omitted += 1;
                continue;
            }
        }
        if last_file != Some(hunk.path) {
            shown.push_str(hunk.header);
            last_file = Some(hunk.path);
        }
        shown.push_str(hunk.text);
    }
    if omitted == 0 && old.is_empty() {
        return None;
    }
    let mut result = format!(
        "[Git diff vs last visible output: {omitted} unchanged hunks omitted, {} new or changed, {} removed]\n",
        after.len() - omitted,
        old.len()
    );
    for hunk in &before {
        if old.contains_key(&hunk.key()) {
            let range = hunk.text.split_once(" @@")?.0;
            writeln!(result, "[Hunk no longer in diff: {} {range} @@]", hunk.path).ok()?;
        }
    }
    result.push_str(&shown);
    Some(result)
}

fn simple_diff(command: &str) -> bool {
    if !command
        .chars()
        .all(|c| c.is_alphanumeric() || " \t-._/".contains(c))
    {
        return false;
    }
    let mut words = command.split_ascii_whitespace();
    if words.next() != Some("git") || words.next() != Some("diff") {
        return false;
    }
    for word in words {
        match word {
            "--" => break,
            "--cached" | "--staged" | "--no-color" | "--no-ext-diff" | "-p" | "--patch" => {}
            _ if word.starts_with("-U") && word[2..].parse::<u32>().is_ok() => {}
            _ if word.starts_with('-') => return false,
            _ => {}
        }
    }
    true
}

struct Hunk<'a> {
    path: &'a str,
    mode: &'a str,
    header: &'a str,
    old_range: &'a str,
    text: &'a str,
}

impl<'a> Hunk<'a> {
    fn key(&self) -> (&'a str, &'a str) {
        (self.path, self.old_range)
    }
}

fn line<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let (head, tail) = rest.split_once('\n')?;
    *rest = tail;
    Some(head)
}

fn count(range: &str) -> Option<usize> {
    let (start, len) = range.split_once(',').unwrap_or((range, "1"));
    start.parse::<usize>().ok()?;
    len.parse().ok()
}

// Accept ordinary unified text patches only. Consume the declared line counts
// so that source lines resembling file headers cannot split a hunk.
fn parse(mut rest: &str) -> Option<Vec<Hunk<'_>>> {
    if rest.contains(['\0', '\x1b', '\u{fffd}']) {
        return None;
    }
    let mut files = HashSet::new();
    let mut hunks = Vec::new();
    while !rest.is_empty() {
        let file = rest;
        let (path, dest) = line(&mut rest)?
            .strip_prefix("diff --git a/")?
            .split_once(" b/")?;
        if path.is_empty() || path != dest || path.contains(['\t', '\r']) || !files.insert(path) {
            return None;
        }
        let mut mode = "";
        if rest.starts_with("index ") {
            let index = line(&mut rest)?.strip_prefix("index ")?;
            let (hashes, bits) = index.split_once(' ').unwrap_or((index, ""));
            let (left, right) = hashes.split_once("..")?;
            if ![left, right]
                .iter()
                .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
                || !matches!(bits, "" | "100644" | "100755")
            {
                return None;
            }
            mode = bits;
        }
        for prefix in ["--- a/", "+++ b/"] {
            if line(&mut rest)?
                .strip_prefix(prefix)?
                .trim_end_matches('\t')
                != path
            {
                return None;
            }
        }
        let header = &file[..file.len() - rest.len()];
        let mut ranges = HashSet::new();
        while rest.starts_with("@@ -") {
            let start = rest;
            let (ranges_text, suffix) = line(&mut rest)?.strip_prefix("@@ -")?.split_once(" @@")?;
            if !suffix.is_empty() && !suffix.starts_with(' ') {
                return None;
            }
            let (old_range, new_range) = ranges_text.split_once(" +")?;
            if !ranges.insert(old_range) {
                return None;
            }
            let mut old = count(old_range)?;
            let mut new = count(new_range)?;
            let mut changed = false;
            while old != 0 || new != 0 {
                let prefix = *line(&mut rest)?.as_bytes().first()?;
                if !matches!(prefix, b' ' | b'+' | b'-') {
                    return None;
                }
                changed |= prefix != b' ';
                if prefix != b'+' {
                    old = old.checked_sub(1)?;
                }
                if prefix != b'-' {
                    new = new.checked_sub(1)?;
                }
                rest = rest
                    .strip_prefix("\\ No newline at end of file\n")
                    .unwrap_or(rest);
            }
            if !changed {
                return None;
            }
            hunks.push(Hunk {
                path,
                mode,
                header,
                old_range,
                text: &start[..start.len() - rest.len()],
            });
        }
        if ranges.is_empty() {
            return None;
        }
    }
    Some(hunks)
}

#[cfg(test)]
mod tests {
    use super::compact;

    const FILE: &str = "diff --git a/x b/x\nindex abc..def 100644\n--- a/x\n+++ b/x\n";
    const ONE: &str = "@@ -1 +1 @@\n-old\n+one\n";
    const TWO: &str = "@@ -20,2 +20,2 @@ fn f()\n context\n--- old\n+++ new\n";

    #[test]
    fn matches_exact_hunks_not_blob_ids_or_other_paths() {
        let previous = format!("{FILE}{ONE}{TWO}");
        let header = FILE.replace("def", "fed");
        let changed = TWO.replace("new", "新\r");
        let added = format!("{}{ONE}", FILE.replace("/x", "/y"));
        let current = format!("{header}{ONE}{changed}{added}");
        let view = compact("git diff --cached -- x y", &current, &[&previous]).unwrap();
        assert!(view.contains("1 unchanged hunks omitted, 2 new or changed, 0 removed"));
        assert!(view.ends_with(&format!("{header}{changed}{added}")));
    }

    #[test]
    fn reports_missing_hunks_and_empty_diff() {
        let previous = format!("{FILE}{ONE}{TWO}");
        let current = format!("{FILE}{ONE}");
        let view = compact("git diff", &current, &[&previous]).unwrap();
        assert!(view.contains("Hunk no longer in diff: x @@ -20,2 +20,2 @@"));
        assert!(!view.contains("+one"));
        let empty = compact("git diff", "", &[&previous]).unwrap();
        assert!(empty.contains("2 removed"));
    }

    #[test]
    fn compares_only_with_latest_visible_snapshot() {
        let a = format!("{FILE}{ONE}{TWO}");
        let b = a.replace("+one", "+two");
        assert!(compact("git diff", &a, &[]).is_none());
        assert!(compact("git diff", &a, &[&a, &b]).unwrap().ends_with(ONE));
        assert!(compact("git diff", &a, &[&a])
            .unwrap()
            .contains("2 unchanged"));
    }

    #[test]
    fn falls_back_on_ambiguous_commands_or_either_invalid_patch() {
        let valid = format!("{FILE}{ONE}");
        for command in [
            "git diff | cat",
            "git diff && git diff",
            "git diff\ngit diff",
            "git diff --stat",
            "git diff $file",
        ] {
            assert!(compact(command, &valid, &[&valid]).is_none());
        }
        for tail in [
            "diff --git a/x b/z\nrename from x\nrename to z\n",
            "diff --git a/y b/y\nBinary files a/y and b/y differ\n",
            "@@ -2 +2 @@\n-old\n",
            ONE,
            "... truncated",
        ] {
            let invalid = format!("{valid}{tail}");
            assert!(compact("git diff", &invalid, &[&valid]).is_none());
            assert!(compact("git diff", &valid, &[&invalid]).is_none());
        }
    }
}
