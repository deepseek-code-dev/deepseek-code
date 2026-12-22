//! Text pasted before a session is allocated uses the same durable data root
//! as pasted images. Forks and queued turns can reuse the immutable reference.
use std::io;
use std::path::{Path, PathBuf};

const DIRECTORY: &str = "data/pasted-text";
pub const DEFAULT_LIMIT: usize = 32 * 1024;

fn inline_limit() -> usize {
    std::env::var("DEEPSEEK_CODE_PASTE_INLINE_BYTES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_LIMIT)
}

pub fn prepare(text: &str) -> io::Result<String> {
    let limit = inline_limit();
    // Zero explicitly forces inline input. A confined worker cannot read
    // outside its workspace; do not substitute an inaccessible reference.
    if limit == 0 || text.len() <= limit || crate::runtime::confined_workspace().is_some() {
        return Ok(text.to_owned());
    }
    let root = crate::runtime::resolve_default_data_dir().map_err(io::Error::other)?;
    project(&root, text, limit)
}

/// Legacy transcripts do not have paste boundaries. Only externalize a
/// complete JSON document or a standalone redacted native document.
pub(crate) fn recover(root: Option<&Path>, text: &str, native: bool) -> Option<String> {
    if text.len() <= DEFAULT_LIMIT || crate::runtime::confined_workspace().is_some() {
        return None;
    }
    let limit = inline_limit();
    if limit == 0 {
        return None;
    }
    project_json(root?, text, limit.max(DEFAULT_LIMIT), native)
        .ok()
        .flatten()
}

pub(crate) fn has_json_attachment(rows: &[serde_json::Value]) -> bool {
    fn has(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::String(text) => text.contains("[Pasted JSON · "),
            serde_json::Value::Array(parts) => parts.iter().any(has),
            serde_json::Value::Object(_) => has(&value["text"]) || has(&value["content"]),
            _ => false,
        }
    }
    rows.iter().any(|row| {
        row["role"] == "user" && (has(&row["content"]) || has(&row["provider_content"]["items"]))
    })
}

#[cfg(test)]
pub(crate) fn prepare_in(root: &Path, text: &str) -> io::Result<String> {
    project(root, text, DEFAULT_LIMIT)
}

// A copied request often includes instructions on either side of a JSON
// document. Only split at a complete JSON value, never at a guessed offset.
fn json_span(text: &str, limit: usize) -> Option<std::ops::Range<usize>> {
    for (start, _) in text.match_indices(['{', '[']).take(16) {
        if text.len() - start <= limit {
            break;
        }
        let mut stream =
            serde_json::Deserializer::from_str(&text[start..]).into_iter::<serde::de::IgnoredAny>();
        if matches!(stream.next(), Some(Ok(_))) && stream.byte_offset() > limit {
            return Some(start..start + stream.byte_offset());
        }
    }
    None
}

/// Display only: opening history must not save a new attachment.
pub fn preview(text: &str) -> String {
    if let Some(span) = json_span(text, DEFAULT_LIMIT) {
        if text.len() - span.len() <= 4096 {
            return format!(
                "{}[Inline JSON · {} bytes]{}",
                &text[..span.start],
                span.len(),
                &text[span.end..]
            );
        }
    }
    format!(
        "{}… [{} bytes]",
        &text[..text.floor_char_boundary(256)],
        text.len()
    )
}

fn project(root: &Path, text: &str, limit: usize) -> io::Result<String> {
    if text.len() <= limit {
        return Ok(text.to_owned());
    }
    match project_json(root, text, limit, false)? {
        Some(prompt) => Ok(prompt),
        None => attachment(root, text, "text"),
    }
}

// Redaction in persisted Responses windows can consume JSON escapes. Use
// physical line boundaries only for standalone, marked documents. Never
// restore the unredacted text from an earlier transcript row.
fn redacted_document(text: &str, limit: usize) -> Option<std::ops::Range<usize>> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim();
        if body.len() > limit
            && body.contains("[REDACTED]")
            && ((body.ends_with('}')
                && body
                    .strip_prefix('{')
                    .is_some_and(|s| s.trim_start().starts_with('"')))
                || (body.starts_with('[') && body.ends_with(']')))
        {
            let start = offset + line.len() - line.trim_start().len();
            return Some(start..start + body.len());
        }
        offset += line.len();
    }
    None
}

fn project_json(
    root: &Path,
    mut text: &str,
    limit: usize,
    native: bool,
) -> io::Result<Option<String>> {
    let mut prompt = String::new();
    while text.len() > limit {
        let redacted = native.then(|| redacted_document(text, limit)).flatten();
        let Some(span) = json_span(text, limit)
            .into_iter()
            .chain(redacted)
            .min_by_key(|span| span.start)
        else {
            break;
        };
        prompt.push_str(&text[..span.start]);
        prompt.push_str(&attachment(root, &text[span.clone()], "JSON")?);
        text = &text[span.end..];
    }
    if prompt.is_empty() {
        return Ok(None);
    }
    prompt.push_str(text);
    Ok(Some(prompt))
}

fn attachment(root: &Path, body: &str, kind: &str) -> io::Result<String> {
    let directory = root.join(DIRECTORY);
    std::fs::create_dir_all(&directory)?;
    let directory = directory.canonicalize()?;
    if directory != root.canonicalize()?.join(DIRECTORY) {
        return Err(io::Error::other("Pasted text directory is redirected"));
    }
    let file = crate::performance::save_output_in(&directory, body.as_bytes())?;
    if !is_attachment(&root.canonicalize()?, &file) || file.to_str().is_none() {
        return Err(io::Error::other("Invalid pasted text path"));
    }
    Ok(format!(
        "[Pasted {kind} · {} bytes · {} chars · Read: {}]",
        body.len(),
        body.chars().count(),
        file.display()
    ))
}

pub(crate) fn is_attachment(root: &Path, target: &Path) -> bool {
    if target.parent() != Some(root.join(DIRECTORY).as_path()) {
        return false;
    }
    let Ok(meta) = target.symlink_metadata() else {
        return false;
    };
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
        return false;
    }
    meta.is_file()
        && target
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".txt"))
            .is_some_and(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn references(root: &Path, message: &str) -> Vec<PathBuf> {
    if !message.contains("[Pasted ") {
        return vec![];
    }
    let Ok(root) = root.canonicalize() else {
        return vec![];
    };
    message
        .split("[Pasted ")
        .skip(1)
        .take(32)
        .filter_map(|s| {
            let (label, rest) = s.split_once(" · Read: ")?;
            let (kind, size) = label.split_once(" · ")?;
            let (bytes, chars) = size.strip_suffix(" chars")?.split_once(" bytes · ")?;
            let bytes = bytes.parse::<u64>().ok()?;
            let chars = chars.parse::<u64>().ok()?;
            if !matches!(kind, "JSON" | "text") || chars > bytes || chars < bytes.div_ceil(4) {
                return None;
            }
            let directory = root.join(DIRECTORY);
            let tail = rest.strip_prefix(directory.to_str()?)?;
            let name = tail
                .strip_prefix(std::path::MAIN_SEPARATOR)?
                .split_once(']')?
                .0;
            let path = directory.join(name);
            (name.len() == 68
                && is_attachment(&root, &path)
                && path.canonicalize().ok()? == path
                && path.metadata().ok()?.len() == bytes)
                .then_some(path)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_paste_preserves_instructions_and_survives_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let json = format!(r#"{{"input":["{}"]}}"#, "中".repeat(227700));
        let input = format!("分析下面的 JSON：\n{json}\n只看工具定义");
        let prompt = prepare_in(root, &input).unwrap();
        assert!(prompt.starts_with("分析下面的 JSON：\n[Pasted JSON"));
        assert!(prompt.ends_with("]\n只看工具定义"));
        assert!(prompt.len() < 512);
        let path = references(root, &prompt).pop().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), json);
        assert_eq!(prepare_in(root, &input).unwrap(), prompt);
        assert!(
            references(root, &prompt.replace(path.to_str().unwrap(), "/etc/passwd")).is_empty()
        );
    }

    #[test]
    fn large_paste_multiple_and_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let small = "a".repeat(DEFAULT_LIMIT);
        assert_eq!(prepare_in(root, &small).unwrap(), small);
        let text = format!("{small}\r\n");
        let a = prepare_in(root, &text).unwrap();
        let b = prepare_in(root, &format!("{small}b")).unwrap();
        let files = references(root, &format!("{a} 对比 {b}"));
        assert_eq!(files.len(), 2);
        assert_eq!(std::fs::read_to_string(&files[0]).unwrap(), text);
        assert!(prepare_in(&files[0], &text).is_err());
    }
}
