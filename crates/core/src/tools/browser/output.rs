use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::{fmt::Write as _, io::Write as _, path::Path};

const PREVIEW: usize = 4000;

fn fields(text: &mut String, data: &Value) {
    if let Some(obj) = data.as_object() {
        for (key, value) in obj {
            if matches!(key.as_str(), "steps" | "vm")
                || (key != "result" && value.is_null())
                || (matches!(key.as_str(), "logs" | "artifacts")
                    && value.as_array().is_some_and(Vec::is_empty))
            {
                continue;
            }
            if let Some(s) = value.as_str() {
                let _ = writeln!(text, "{key}: {s}");
            } else {
                let _ = writeln!(text, "{key}: {value}");
            }
        }
    } else if !data.is_null() {
        let _ = writeln!(text, "{data}");
    }
}

pub(super) fn render(root: &Path, id: i64, v: &Value) -> Result<String> {
    let ok = v["ok"]
        .as_bool()
        .context("Invalid dsb response: missing ok; do not replay")?;
    let mut text = format!(
        "run_script {}\n{}\n",
        if ok { "OK" } else { "FAILED" },
        super::bound(id)
    );
    if let Some(msg) = v["msg"].as_str().filter(|s| !s.is_empty()) {
        let _ = writeln!(text, "{msg}");
    }
    fields(&mut text, &v["data"]);
    if !v["error"].is_null() {
        let _ = writeln!(text, "error: {}", v["error"]);
    }
    if let Some((cut, _)) = text.char_indices().nth(PREVIEW) {
        let dir = crate::data_layout::DataLayout::from_root(root).cache_dir("tool-outputs");
        let saved = (|| -> std::io::Result<_> {
            std::fs::create_dir_all(&dir)?;
            let mut file = tempfile::Builder::new()
                .prefix("browser-")
                .suffix(".txt")
                .tempfile_in(dir)?;
            file.write_all(text.as_bytes())?;
            Ok(file.keep()?.1)
        })();
        text.truncate(cut);
        match saved {
            Ok(path) => write!(text, "\n[truncated; full output: {}]", path.display())?,
            Err(e) => write!(
                text,
                "\n[truncated; could not save full output: {e}; do not repeat the action]"
            )?,
        }
    }
    if !ok {
        bail!("{text}");
    }
    Ok(text.trim_end().to_owned())
}
