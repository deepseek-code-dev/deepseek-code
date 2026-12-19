//! `/repos`: the Git repositories on this machine that sessions can use.
use anyhow::{ensure, Result};
use deepseek_code_core::tools::repositories;
use std::path::Path;

pub(crate) fn run(data_dir: &Path, cwd: &Path, argument: &str) -> Result<String> {
    let (action, rest) = argument
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((argument.trim(), ""));
    let included = match action {
        "add" => Some(true),
        "ignore" => Some(false),
        "forget" => None,
        "scan" if rest.is_empty() => {
            let count = repositories::rescan(data_dir)?;
            return Ok(format!("Found {count} repositories."));
        }
        _ => return list(data_dir, argument.trim()),
    };
    ensure!(!rest.trim().is_empty(), "Usage: /repos {action} DIR");
    let folder = repositories::absolute(rest, cwd)?;
    ensure!(
        included.is_none() || folder.is_dir(),
        "No such folder: {}",
        folder.display()
    );
    repositories::choose_folder(data_dir, &folder, included)?;
    let path = folder.display();
    Ok(match included {
        Some(true) => {
            let count = repositories::rescan(data_dir)?;
            format!("Added {path}. Found {count} repositories.")
        }
        Some(false) => format!("Repositories in {path} are no longer listed."),
        None => format!("{path} is neither added nor ignored now."),
    })
}

fn list(data_dir: &Path, text: &str) -> Result<String> {
    let found = repositories::search(data_dir, text)?;
    let mut output = if found.is_empty() {
        "No matching repositories. Run /repos scan to look again, or /repos add DIR.\n".into()
    } else {
        repositories::render(&found)
    };
    if text.is_empty() {
        for (folder, included) in repositories::folders(data_dir)? {
            let kind = if included { "Added" } else { "Ignored" };
            output.push_str(&format!("{kind} folder: {}\n", folder.display()));
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_added_ignored_and_forgotten() {
        let root = tempfile::tempdir().unwrap();
        let (data, code) = (root.path().join("data-dir"), root.path().join("code"));
        std::fs::create_dir_all(code.join("demo")).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        assert!(run(&data, root.path(), "add missing").is_err());
        assert!(run(&data, root.path(), "ignore").is_err());
        assert!(run(&data, root.path(), "nothing-here")
            .unwrap()
            .starts_with("No matching"));
        run(&data, root.path(), "ignore code").unwrap();
        let listed = run(&data, root.path(), "").unwrap();
        assert!(listed.contains(&format!("Ignored folder: {}", code.display())));
        run(&data, root.path(), "forget ./code").unwrap();
        assert!(!run(&data, root.path(), "").unwrap().contains("Ignored"));
    }
}
