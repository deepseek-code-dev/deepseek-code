//! Files a prompt can mention with `@`: the list for completion and the text
//! that is attached. A remote project runs the same code on its host.
use serde_json::{json, Value};
use std::path::Path;

const MAX_FILE_BYTES: u64 = 200 * 1024;
const MAX_ENTRIES: usize = 100;
const MAX_FILES: usize = 20_000;

/// Directories never offered by `@` file completion.
const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "__pycache__",
    "vendor",
];

/// Project files and directories (with a trailing `/`) relative to `root`,
/// with `/` separators, for `@` mentions.
pub fn list(root: &Path) -> Vec<String> {
    if let Some(files) = crate::remote_project::known_files(root) {
        return files;
    }
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => {
                    if !SKIPPED_DIRS.contains(&name.as_str()) {
                        // Directories can be mentioned too, as in the reference CLI.
                        if let Ok(relative) = path.strip_prefix(root) {
                            files.push(format!(
                                "{}/",
                                relative.to_string_lossy().replace('\\', "/")
                            ));
                        }
                        pending.push(path);
                    }
                }
                Ok(kind) if kind.is_file() => {
                    if let Ok(relative) = path.strip_prefix(root) {
                        files.push(relative.to_string_lossy().replace('\\', "/"));
                    }
                }
                _ => {}
            }
            if files.len() >= MAX_FILES {
                return files;
            }
        }
    }
    files.sort();
    files
}

/// The text a mention attaches: a small text file or the names in a directory.
fn attachment(root: &Path, mention: &str) -> Option<String> {
    let path = root.join(mention);
    let metadata = std::fs::metadata(&path).ok()?;
    if metadata.is_dir() {
        let mut entries: Vec<String> = std::fs::read_dir(&path)
            .ok()?
            .flatten()
            .map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    format!("{name}/")
                } else {
                    name
                }
            })
            .collect();
        entries.sort();
        let more = entries.len().saturating_sub(MAX_ENTRIES);
        entries.truncate(MAX_ENTRIES);
        if more > 0 {
            entries.push(format!("\u{2026} {more} more"));
        }
        return Some(format!(
            "<mentioned-directory path=\"{mention}\">\n{}\n</mentioned-directory>",
            entries.join("\n")
        ));
    }
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    if crate::media::detect(&bytes).is_some() {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    Some(format!(
        "<mentioned-file path=\"{mention}\">\n{}\n</mentioned-file>",
        text.trim_end()
    ))
}

pub(crate) fn attach_here(root: &Path, mentions: &[String], limit: usize) -> Vec<String> {
    mentions
        .iter()
        .filter_map(|mention| attachment(root, mention))
        .take(limit)
        .collect()
}

/// The attachments of the mentioned paths that exist, at most `limit`.
pub async fn attach(workspace: &Path, mentions: Vec<String>, limit: usize) -> Vec<String> {
    let Some(project) = crate::remote_project::Project::of(workspace) else {
        return attach_here(workspace, &mentions, limit);
    };
    let work = crate::remote_project::protocol::Work::Mentions { paths: mentions, limit };
    match crate::remote_project::call(&project, None, work, None).await {
        Ok(Value::Array(texts)) => {
            texts.iter().filter_map(|text| text.as_str().map(str::to_owned)).collect()
        }
        Ok(_) => Vec::new(),
        Err(error) => {
            // The prompt still names the path, so the model can read it.
            tracing::warn!(%error, "Attaching mentioned files of a remote project");
            Vec::new()
        }
    }
}

pub(crate) fn listed(root: &Path) -> Value {
    json!(list(root))
}
