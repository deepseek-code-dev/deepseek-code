//! Select fields from configuration files without returning the rest of the file.
use super::MAX_TEXT_BYTES;
use anyhow::{anyhow, bail, ensure, Result};
use serde_json::{json, Map, Value};
use std::io::Read;
use std::path::Path;

const MAX_INPUT: usize = 4 * 1024 * 1024;
const MAX_SELECTORS: usize = 32;

pub(super) fn schema() -> Value {
    json!({"type":"array", "minItems":1, "maxItems":MAX_SELECTORS,
        "items":{"type":"string","minLength":1,"maxLength":512},
        "description":"Dotted paths (zero-based arrays) or JSON Pointers such as /scripts/test.unit. XML includes the root, @attributes, #text and arrays for repeated children. UTF-8, max 4 MiB."})
}

pub(super) fn read(path: &Path, extension: &str, input: &Value) -> Result<Value> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_INPUT as u64 + 1)
        .read_to_end(&mut bytes)?;
    render(&bytes, extension, input)
}

pub(super) fn render(bytes: &[u8], extension: &str, input: &Value) -> Result<Value> {
    ensure!(
        bytes.len() <= MAX_INPUT,
        "select requires a file up to 4 MiB"
    );
    for arg in [
        "offset",
        "limit",
        "pages",
        "start_seconds",
        "end_seconds",
        "fps",
        "resolution",
        "output",
        "scan",
    ] {
        ensure!(input.get(arg).is_none(), "Cannot combine select with {arg}");
    }
    let paths = input["select"]
        .as_array()
        .filter(|items| (1..=MAX_SELECTORS).contains(&items.len()))
        .ok_or_else(|| anyhow!("select requires 1–{MAX_SELECTORS} paths"))?;
    let text = std::str::from_utf8(bytes)?.trim_start_matches('\u{feff}');
    // Parser errors (especially TOML) may quote lines containing unrelated secrets.
    let root: Value = match extension {
        "json" | "jsonc" => serde_json::from_str(text)
            // tsconfig.json and editor settings allow comments.
            .or_else(|_| serde_json::from_str(&plain_json(text)))
            .map_err(|e| anyhow!("Invalid JSON at {}:{}", e.line(), e.column()))?,
        "toml" => toml::from_str(text).map_err(|_| anyhow!("Invalid TOML"))?,
        "yaml" | "yml" => serde_yaml::from_str(text).map_err(|_| anyhow!("Invalid YAML"))?,
        "xml" => {
            let options = roxmltree::ParsingOptions {
                nodes_limit: 100_000,
                allow_dtd: false,
                ..Default::default()
            };
            let doc = roxmltree::Document::parse_with_options(text, options)
                .map_err(|e| anyhow!("Invalid or unsupported XML at {}", e.pos()))?;
            let root = doc.root_element();
            Value::Object(Map::from_iter([(
                root.tag_name().name().into(),
                element(root, 0)?,
            )]))
        }
        _ => bail!("select supports .json, .jsonc, .toml, .yaml, .yml and .xml files"),
    };
    let mut values = Map::new();
    let mut missing = Vec::new();
    let mut size = 0;
    for path in paths {
        let path = path
            .as_str()
            .filter(|s| !s.is_empty() && s.chars().count() <= 512)
            .ok_or_else(|| anyhow!("Each select path must contain 1–512 characters"))?;
        let value = if path.starts_with('/') {
            root.pointer(path)
        } else {
            path.split('.').try_fold(&root, |v, key| match v {
                Value::Array(items) => items.get(key.parse::<usize>().ok()?),
                _ => v.get(key),
            })
        };
        if let Some(value) = value {
            if values.contains_key(path) {
                continue;
            }
            let mut value = value.clone();
            if input["raw"] != true {
                collapse(&mut value);
            }
            size += serde_json::to_vec(&value)?.len();
            ensure!(
                size <= MAX_INPUT,
                "Selected values exceed 4 MiB; select fewer fields"
            );
            values.insert(path.into(), value);
        } else {
            missing.push(path);
        }
    }
    let content = json!({"values": values, "missing": missing}).to_string();
    ensure!(
        content.len() <= MAX_TEXT_BYTES || input["allow_large"] == true,
        "Selected content exceeds 256 KiB; narrow select or use allow_large=true"
    );
    Ok(json!({"content":content}))
}

/// Replaces comments and trailing commas with spaces, so positions stay right.
fn plain_json(text: &str) -> String {
    let mut out = text.as_bytes().to_vec();
    let mut comma = None;
    // The last byte that is neither space nor comment.
    let mut last = b'[';
    let mut at = 0;
    while at < out.len() {
        let end = match (out[at], out.get(at + 1)) {
            (b'"', _) => {
                let mut end = at + 1;
                while end < out.len() && out[end] != b'"' {
                    end += if out[end] == b'\\' { 2 } else { 1 };
                }
                comma = None;
                last = b'"';
                at = end + 1;
                continue;
            }
            (b'/', Some(b'/')) => {
                text[at..].find(['\n', '\r']).map_or(out.len(), |length| at + length)
            }
            (b'/', Some(b'*')) => match text[at + 2..].find("*/") {
                Some(length) => at + length + 4,
                None => return text.to_owned(),
            },
            (byte, _) => {
                match byte {
                    // Only after a value: `[,]` stays an error.
                    b',' => comma = (!matches!(last, b'[' | b'{' | b',')).then_some(at),
                    b']' | b'}' => {
                        if let Some(comma) = comma.take() {
                            out[comma] = b' ';
                        }
                    }
                    _ if byte.is_ascii_whitespace() => {}
                    _ => comma = None,
                }
                if !byte.is_ascii_whitespace() {
                    last = byte;
                }
                at += 1;
                continue;
            }
        };
        out[at..end].iter_mut().filter(|byte| !matches!(byte, b'\n' | b'\r')).for_each(|byte| *byte = b' ');
        at = end;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

fn collapse(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(collapse),
        Value::Object(map) => map.values_mut().for_each(collapse),
        Value::String(text) => *text = super::super::base64_collapse::collapse(text).0,
        _ => {}
    }
}

fn element(node: roxmltree::Node<'_, '_>, depth: usize) -> Result<Value> {
    ensure!(depth < 64, "XML exceeds 64 levels");
    let mut fields = Map::new();
    for attr in node.attributes() {
        let old = fields.insert(format!("@{}", attr.name()), Value::from(attr.value()));
        ensure!(old.is_none(), "Ambiguous XML attribute name");
    }
    let mut text = String::new();
    for child in node.children() {
        if child.is_text() {
            text.push_str(child.text().unwrap_or_default());
        } else if child.is_element() {
            let next = element(child, depth + 1)?;
            let slot = fields.entry(child.tag_name().name()).or_insert(Value::Null);
            match slot {
                Value::Null => *slot = next,
                Value::Array(items) => items.push(next),
                _ => *slot = Value::Array(vec![slot.take(), next]),
            }
        }
    }
    if fields.is_empty() {
        return Ok(Value::from(text.trim()));
    }
    if !text.trim().is_empty() {
        fields.insert("#text".into(), Value::from(text.trim()));
    }
    Ok(Value::Object(fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_with_comments_and_trailing_commas_is_readable() {
        let text = "{\n  // \u{4e2d} \"x\": 1,\n  \"url\": \"http://a/*b*/,]\\\"//\", /* c, */\n  \"list\": [1, 2, // last\n  ],\n}\n";
        for extension in ["json", "jsonc"] {
            let input = json!({"select":["url", "list"]});
            let out = render(text.as_bytes(), extension, &input).unwrap();
            let out: Value = serde_json::from_str(out["content"].as_str().unwrap()).unwrap();
            assert_eq!(out["values"], json!({"url":"http://a/*b*/,]\"//","list":[1, 2]}));
        }
        for (bad, position) in [("{\n// x\n\"a\" 1}", "3:5"), ("[,]", "1:"), ("{} /* x", "1:"), ("[1,,]", "1:"), ("\"a\\", "1:")] {
            let error = render(bad.as_bytes(), "json", &json!({"select":["a"]})).unwrap_err();
            assert!(error.to_string().contains(position), "{bad}: {error}");
        }
    }
}
