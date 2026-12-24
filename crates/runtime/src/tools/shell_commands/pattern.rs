//! POSIX patterns, as `grep` and `sed` read them.
use super::*;
use regex::bytes::{Regex, RegexBuilder};

/// Translates a pattern. Without `extended`, `\(` groups and `(` is itself.
///
/// Of alternatives that match at one place the first wins, not the longest.
fn translate(pattern: &str, extended: bool) -> Run<String> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut at = 0;
    // Whether a repetition here would have nothing to repeat.
    let mut start = true;
    while at < chars.len() {
        let char = chars[at];
        at += 1;
        let (special, char) = match char {
            '\\' => {
                let Some(&next) = chars.get(at) else {
                    return unsupported("a pattern ending in \\");
                };
                at += 1;
                if next.is_ascii_digit() {
                    return unsupported("a back-reference in a pattern");
                }
                if "wWsSbB<>".contains(next) {
                    out.push('\\');
                    out.push(next);
                    start = false;
                    continue;
                }
                if matches!(next, 'n' | 't' | 'r') {
                    out.push('\\');
                    out.push(next);
                    start = false;
                    continue;
                }
                (!extended && "(){}|+?".contains(next), next)
            }
            '[' => {
                at = bracket(&chars, at, &mut out)?;
                start = false;
                continue;
            }
            '.' => {
                out.push('.');
                start = false;
                continue;
            }
            '*' if !start => {
                out.push('*');
                continue;
            }
            '^' if extended || start => {
                out.push('^');
                continue;
            }
            '$' => {
                let rest = &chars[at..];
                let last = rest.is_empty() || matches!(rest, ['\\', ')' | '|', ..]) || extended;
                out.push_str(if last { "$" } else { "\\$" });
                start = false;
                continue;
            }
            char => (extended && "(){}|+?".contains(char), char),
        };
        if special && char == '{' {
            let close: &[char] = if extended { &['}'] } else { &['\\', '}'] };
            let end = (at..chars.len()).find(|end| chars[*end..].starts_with(close));
            let count: Option<String> = end.map(|end| chars[at..end].iter().collect());
            let valid = |count: &str| {
                count.starts_with(|char: char| char.is_ascii_digit())
                    && count
                        .chars()
                        .all(|char| char.is_ascii_digit() || char == ',')
                    && count.matches(',').count() < 2
            };
            match (end, count) {
                (Some(end), Some(count)) if !start && valid(&count) => {
                    out.push_str(&format!("{{{count}}}"));
                    at = end + close.len();
                }
                _ if extended => out.push_str("\\{"),
                _ => return unsupported("this repetition"),
            }
            start = false;
        } else if special && !(start && "+?".contains(char)) && char != '}' {
            out.push(char);
            start = matches!(char, '(' | '|');
        } else {
            out.push_str(&regex::escape(&char.to_string()));
            start = false;
        }
    }
    Ok(out)
}

/// Copies a bracket expression, where a backslash is an ordinary character.
fn bracket(chars: &[char], mut at: usize, out: &mut String) -> Run<usize> {
    out.push('[');
    if chars.get(at) == Some(&'^') {
        out.push('^');
        at += 1;
    }
    let first = at;
    loop {
        let Some(&char) = chars.get(at) else {
            return unsupported("a pattern with an open [");
        };
        at += 1;
        match char {
            ']' if at - 1 > first => {
                out.push(']');
                return Ok(at);
            }
            '[' if chars.get(at) == Some(&':') => {
                let Some(end) =
                    (at + 1..chars.len()).find(|end| chars[*end..].starts_with(&[':', ']']))
                else {
                    return unsupported("a pattern with an open [:");
                };
                out.extend(&chars[at - 1..end + 2]);
                at = end + 2;
            }
            '[' if matches!(chars.get(at), Some('.' | '=')) => return unsupported("this set"),
            // `sed` and `grep` both read these two as in other languages.
            '\\' if matches!(chars.get(at), Some('n' | 't')) => {
                out.push('\\');
                out.push(chars[at]);
                at += 1;
            }
            '-' => out.push(if at - 1 == first || chars.get(at) == Some(&']') {
                '\u{0}'
            } else {
                '-'
            }),
            '\\' | '[' | ']' | '&' | '~' | '^' => {
                out.push('\\');
                out.push(char);
            }
            char => out.push(char),
        }
        // A dash at either end is itself.
        if out.ends_with('\u{0}') {
            out.pop();
            out.push_str("\\-");
        }
    }
}

pub(super) fn compile(pattern: &str, extended: bool, ignore_case: bool) -> Run<Regex> {
    build(&translate(pattern, extended)?, ignore_case)
}

pub(super) fn build(pattern: &str, ignore_case: bool) -> Run<Regex> {
    match RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .build()
    {
        Ok(regex) => Ok(regex),
        Err(_) => unsupported(format!("the pattern {pattern}")),
    }
}

/// One pattern out of several, for `grep`.
pub(super) fn any(
    patterns: &[String],
    kind: char,
    ignore_case: bool,
    word: bool,
    line: bool,
) -> Run<Regex> {
    let mut parts = Vec::new();
    for pattern in patterns.iter().flat_map(|text| text.split('\n')) {
        parts.push(match kind {
            'F' => regex::escape(pattern),
            'P' => pattern.to_owned(),
            kind => translate(pattern, kind == 'E')?,
        });
    }
    let mut pattern = format!("(?:{})", parts.join(")|(?:"));
    if line {
        pattern = format!("^(?:{pattern})$");
    } else if word {
        pattern = format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}");
    }
    build(&pattern, ignore_case)
}
