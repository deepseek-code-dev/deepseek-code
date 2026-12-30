//! Model-only projection of ordinary text Reads. Unknown result shapes use the
//! existing renderer; neither the executor nor its JSON needs to know this format.
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write;

const BATCH_BYTES: usize = 48 * 1024;

fn entries(input: &Value) -> Option<&[Value]> {
    if input["files"].is_null() {
        Some(std::slice::from_ref(input))
    } else {
        Some(input["files"].as_array()?.as_slice())
    }
}

fn path(entry: &Value) -> Option<&str> {
    let path = entry["file_path"].as_str()?;
    (!path.is_empty() && !path.contains(['\n', '\r'])).then_some(path)
}

fn offset(entry: &Value) -> usize {
    entry["offset"].as_u64().unwrap_or(1).max(1) as usize
}

fn numbered(line: &str) -> Option<(usize, &str)> {
    let (number, text) = line.split_once('\t')?;
    Some((number.trim_start_matches(' ').parse().ok()?, text))
}

// Only numbered rows are evidence. In particular, a header, an earlier
// omission notice or the unshown suffix of a preview never covers any lines.
type Visible<'a> = HashMap<(&'a str, usize), Option<&'a str>>;

fn remember<'a>(visible: &mut Visible<'a>, input: &'a Value, shown: &'a str) -> Option<()> {
    let files = entries(input)?;
    let sections: Vec<_> = shown.split("\n\n").collect();
    if files.len() != sections.len() {
        return None;
    }
    for (entry, section) in files.iter().zip(sections) {
        let path = path(entry)?;
        let mut lines = section.split('\n');
        let header = lines.next()?.strip_prefix(path)?.strip_prefix(' ')?;
        if matches!(header, "error" | "empty")
            || header.starts_with("warning")
            || header.ends_with(" out of range")
        {
            continue;
        }
        let (range, total) = header.strip_prefix("lines ")?.split_once('/')?;
        let (start, end) = range.split_once('-')?;
        let start = start.parse::<usize>().ok()?;
        let end = end.parse::<usize>().ok()?;
        if start != offset(entry)
            || end > total.parse::<usize>().ok()?
            || end < start
            || end - start >= entry["limit"].as_u64().unwrap_or(2000) as usize
        {
            continue;
        }
        for (number, text) in lines.filter_map(numbered) {
            if (start..=end).contains(&number) {
                visible
                    .entry((path, number))
                    .and_modify(|old| {
                        if *old != Some(text) {
                            *old = None;
                        }
                    })
                    .or_insert(Some(text));
            }
        }
    }
    Some(())
}

struct Section<'a> {
    path: &'a str,
    start: usize,
    total: usize,
    // End line (inclusive) and rendered text, grouping adjacent omissions.
    rows: Vec<(usize, Cow<'a, str>)>,
    note: String,
    preview: bool,
}

impl Section<'_> {
    fn bytes(&self) -> usize {
        self.note.len()
            + self
                .rows
                .iter()
                .map(|(_, row)| row.len() + 1)
                .sum::<usize>()
    }

    fn render(&self, budget: usize) -> String {
        let mut body = String::new();
        let mut end = 0;
        for (number, row) in &self.rows {
            // Keep at least one whole row, even if a single line is huge.
            if self.preview && end != 0 && body.len() + row.len() + 1 > budget {
                break;
            }
            body.push('\n');
            body.push_str(row);
            end = *number;
        }
        if end == 0 {
            return format!("{} {}", self.path, self.note);
        }
        if end < self.total {
            let _ = write!(body, "\n[continue with offset={} limit=400]", end + 1);
        }
        format!(
            "{} lines {}-{end}/{}{body}{}",
            self.path, self.start, self.total, self.note
        )
    }
}

// Give short files their full text first, then split the remaining bytes
// equally between large files. Explicit ranges and forced entries are fixed.
fn share(sections: &[Section<'_>]) -> usize {
    let mut remaining = BATCH_BYTES;
    let mut sizes = Vec::new();
    for section in sections {
        if section.preview {
            sizes.push(section.bytes());
        } else {
            remaining = remaining.saturating_sub(section.bytes());
        }
    }
    sizes.sort_unstable();
    for (i, size) in sizes.iter().enumerate() {
        let cap = remaining / (sizes.len() - i);
        if *size > cap {
            return cap;
        }
        remaining -= size;
    }
    usize::MAX
}

pub(super) fn compact(
    input: &Value,
    raw: &str,
    previous: &[(&Value, &str)],
    format: bool,
    dedup: bool,
) -> Option<String> {
    let mut visible = Visible::new();
    if dedup && input["force"] != true {
        for &(args, shown) in previous {
            let _ = remember(&mut visible, args, shown);
        }
    }
    if !format && visible.is_empty() {
        return None;
    }
    let result: Value = serde_json::from_str(raw).ok()?;
    let files = entries(input)?;
    let meta = entries(&result)?;
    let batch = input["files"].is_array();
    if files.is_empty() || files.len() != meta.len() || batch != result["files"].is_array() {
        return None;
    }
    let mut parts = result["content"].as_str()?.split("\n\n");
    let mut sections = Vec::new();
    let mut omitted = false;
    for (entry, info) in files.iter().zip(meta) {
        let path = path(entry)?;
        let force = input["force"] == true || entry["force"] == true;
        let mut body = parts.next()?;
        let error = if batch {
            let display = info["file_path"].as_str()?;
            if display != path && display != path.replace('\\', "/") {
                return None;
            }
            let ok = info["ok"].as_bool()?;
            let suffix = if ok { "" } else { " (error)" };
            body = body.strip_prefix(&format!("=== {display}{suffix} ===\n"))?;
            !ok
        } else {
            result["is_error"] == true
        };
        let mut section = Section {
            path,
            start: offset(entry),
            total: 0,
            rows: Vec::new(),
            note: String::new(),
            preview: format
                && batch
                && !force
                && entry["offset"].is_null()
                && entry["limit"].is_null(),
        };
        if error || body.starts_with("<system-reminder>Warning:") {
            if batch && error && info["error"] != body {
                return None;
            }
            section.note = if error {
                format!("error\n{body}")
            } else {
                let total = info["lines"].as_u64()? as usize;
                if format && total == 0 {
                    "empty".into()
                } else if format && section.start > total {
                    format!("{total} lines, offset {} out of range", section.start)
                } else {
                    format!("warning ({total} lines)\n{body}")
                }
            };
            section.preview = false;
            sections.push(section);
            continue;
        }
        section.total = info["lines"].as_u64()? as usize;
        let mut lines = body.split('\n').peekable();
        let mut next = section.start;
        while let Some(line) = lines.next() {
            if lines.peek().is_none()
                && line.starts_with('(')
                && line.ends_with(
                    "long base64 blocks were collapsed; read with raw: true to see them.)",
                )
            {
                section.note = format!("\n{line}");
                break;
            }
            let (number, text) = numbered(line)?;
            if number != next || number > section.total {
                return None;
            }
            next = number.checked_add(1)?;
            if !force && visible.get(&(path, number)) == Some(&Some(text)) {
                omitted = true;
                while let Some((n, t)) = lines.peek().and_then(|line| numbered(line)) {
                    if n != next || n > section.total || visible.get(&(path, n)) != Some(&Some(t)) {
                        break;
                    }
                    lines.next();
                    next = n.checked_add(1)?;
                }
                let last = next - 1;
                section.rows.push((
                    last,
                    Cow::Owned(format!(
                        "[lines {number}-{last} already visible; force=true to repeat]"
                    )),
                ));
            } else {
                section.rows.push((
                    number,
                    Cow::Borrowed(if format {
                        line.trim_start_matches(' ')
                    } else {
                        line
                    }),
                ));
            }
        }
        if section.rows.is_empty() {
            return None;
        }
        sections.push(section);
    }
    if parts.next().is_some() || (!format && !omitted) {
        return None;
    }
    let budget = share(&sections);
    Some(
        sections
            .iter()
            .map(|s| s.render(budget))
            .collect::<Vec<_>>()
            .join("\n\n"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compact_read_empty_and_out_of_range_are_single_line_statuses() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("empty.log"), "").unwrap();
        std::fs::write(dir.path().join("test.txt"), "one\ntwo").unwrap();
        let render = |args: &Value| {
            let raw = crate::tools::read::execute(args.clone(), dir.path().to_str().unwrap())
                .unwrap()
                .to_string();
            compact(args, &raw, &[], true, true).unwrap()
        };
        let empty = json!({"file_path":"empty.log"});
        let past = json!({"file_path":"test.txt","offset":3});
        assert_eq!(render(&empty), "empty.log empty");
        assert_eq!(render(&past), "test.txt 2 lines, offset 3 out of range");
        let batch = json!({"files":[empty,past,{"file_path":"test.txt"}]});
        let shown = render(&batch);
        assert_eq!(shown, "empty.log empty\n\ntest.txt 2 lines, offset 3 out of range\n\ntest.txt lines 1-2/2\n1\tone\n2\ttwo");
        let mut visible = Visible::new();
        remember(&mut visible, &batch, &shown).unwrap();
        assert_eq!(visible.len(), 2);
    }

    #[test]
    fn compact_ranges_keep_indentation_and_dedup_only_visible_rows() {
        let args = json!({"file_path":"a"});
        let first = json!({"file_path":"a","offset":2,"limit":2});
        let raw = json!({"lines":4,"content":"     1\tx\n     2\t  y  \n     3\t\tz\n     4\tx"})
            .to_string();
        let middle = json!({"lines":4,"content":"     2\t  y  \n     3\t\tz"}).to_string();
        let shown = compact(&first, &middle, &[], true, true).unwrap();
        assert_eq!(
            shown,
            "a lines 2-3/4\n2\t  y  \n3\t\tz\n[continue with offset=4 limit=400]"
        );
        let partial = compact(&args, &raw, &[(&first, &shown)], true, true).unwrap();
        assert_eq!(
            partial,
            "a lines 1-4/4\n1\tx\n[lines 2-3 already visible; force=true to repeat]\n4\tx"
        );
        let repeat = compact(
            &args,
            &raw,
            &[(&args, &partial), (&first, &shown)],
            true,
            true,
        )
        .unwrap();
        assert!(repeat.contains("1-4 already visible"));
        let unseen = compact(&args, &raw, &[(&args, &partial)], true, true).unwrap();
        assert!(unseen.contains("2\t  y  \n3\t\tz"));
        assert!(compact(&args, &raw, &[], false, false).is_none());
    }

    #[test]
    fn mismatched_path_body_or_conflicting_history_never_hide_text() {
        let a = json!({"file_path":"a"});
        let b = json!({"file_path":"b"});
        let raw = json!({"lines":1,"content":"     1\t x"}).to_string();
        let old = "a lines 1-1/1\n1\tx";
        let exact = "a lines 1-1/1\n1\t x";
        for history in [
            vec![(&b, exact)],
            vec![(&a, old)],
            vec![(&a, exact), (&a, old)],
            vec![(&b, "b lines 1-1/1\n1\t x")],
        ] {
            assert_eq!(compact(&a, &raw, &history, true, true).unwrap(), exact);
        }
        assert_eq!(
            compact(&a, &raw, &[(&a, exact)], true, false).unwrap(),
            exact
        );
        for other in [
            json!({"content":"image","image":{}}),
            json!({"content":"notebook","cells":2}),
            json!({"content":"     2\tx","lines":3}),
        ] {
            assert!(compact(&a, &other.to_string(), &[], true, true).is_none());
        }
    }

    #[test]
    fn batch_reallocates_short_files_and_reports_errors_and_exact_continuations() {
        let mut args = json!({"files":[{"file_path":"a"},{"file_path":"bad"},{"file_path":"b"}]});
        let long = (1..=100)
            .map(|n| format!("{n:>6}\t{}", "文".repeat(330)))
            .collect::<Vec<_>>()
            .join("\n");
        let raw = json!({"files":[{"file_path":"a","ok":true,"lines":100},{"file_path":"bad","ok":false,"error":"missing"},{"file_path":"b","ok":true,"lines":1}],
            "content":format!("=== a ===\n{long}\n\n=== bad (error) ===\nmissing\n\n=== b ===\n     1\tshort")}).to_string();
        let preview = compact(&args, &raw, &[], true, true).unwrap();
        assert!(preview.starts_with("a lines 1-49/100\n"));
        assert!(preview.ends_with(
            "[continue with offset=50 limit=400]\n\nbad error\nmissing\n\nb lines 1-1/1\n1\tshort"
        ));
        let prior = args.clone();
        let history = [(&prior, preview.as_str())];
        args["files"][0]["limit"] = json!(100);
        let explicit = compact(&args, &raw, &history, true, true).unwrap();
        assert!(explicit.contains("1-49 already visible") && explicit.contains("\n100\t"));
        assert!(!explicit.contains("short"));
        args["files"][0]["limit"] = Value::Null;
        args["files"][0]["force"] = json!(true);
        let forced = compact(&args, &raw, &history, true, true).unwrap();
        assert!(
            forced.contains("\n1\t文") && forced.contains("\n100\t") && !forced.contains("short")
        );
        args["force"] = json!(true);
        assert!(compact(&args, &raw, &history, true, true)
            .unwrap()
            .contains("short"));
    }
}
