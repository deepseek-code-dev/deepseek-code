//! `@path` mentions in a prompt. As in the reference CLI, a mentioned text file
//! is attached with its contents and a mentioned directory with its entries,
//! so the model does not need a separate Read call.
use std::path::Path;

const MAX_FILES: usize = 10;

/// Mentioned paths in order of appearance, without duplicates.
fn mentioned(prompt: &str) -> Vec<&str> {
    let mut paths = Vec::new();
    for word in prompt.split_whitespace() {
        let Some(path) = word.strip_prefix('@') else { continue };
        // Trailing punctuation belongs to the sentence, not the path.
        let path = path.trim_end_matches(|ch: char| matches!(ch, ',' | '.' | ';' | ':' | ')' | '?' | '!' | '"' | '\''));
        if !path.is_empty() && !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// The prompt with mentioned files and directories attached, or `None` when
/// nothing was mentioned.
pub async fn expand(workspace: &Path, prompt: &str) -> Option<String> {
    let paths: Vec<String> = mentioned(prompt).into_iter().map(str::to_owned).collect();
    if paths.is_empty() {
        return None;
    }
    let attachments =
        deepseek_code_core::services::project_files::attach(workspace, paths, MAX_FILES).await;
    if attachments.is_empty() {
        return None;
    }
    Some(format!("{prompt}\n\n{}", attachments.join("\n\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mentioned_files_and_directories_are_attached() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.path().join("logo.png"), [0x89, 0x50, 0xff, 0xfe]).unwrap();
        let expanded = expand(dir.path(), "explain @src/main.rs, then list @src.").await.unwrap();
        assert!(expanded.starts_with("explain @src/main.rs, then list @src."));
        assert!(expanded.contains("<mentioned-file path=\"src/main.rs\">\nfn main() {}\n</mentioned-file>"));
        assert!(expanded.contains("<mentioned-directory path=\"src\">\nmain.rs\n</mentioned-directory>"));
        assert!(expand(dir.path(), "look at @logo.png and @missing.txt").await.is_none());
        assert!(expand(dir.path(), "email me at a@b.c").await.is_none());
    }
}
