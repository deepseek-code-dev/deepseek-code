//! The project list of `/projects`, in chats and in the terminal.
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    pub path: PathBuf,
    pub title: String,
    pub used: Option<DateTime<Utc>>,
}

pub(crate) fn folder_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Every folder that still exists, the one used last first. Folders made for
/// one task, in the temporary or a hidden directory, are left out.
pub fn collect(
    found: impl IntoIterator<Item = (PathBuf, Option<String>, Option<DateTime<Utc>>)>,
) -> Vec<Project> {
    let temporary = std::env::temp_dir();
    let temporary = temporary.canonicalize().unwrap_or(temporary);
    // Many sessions share a folder; look at each on disk once.
    let mut known: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut projects: HashMap<PathBuf, Project> = HashMap::new();
    for (path, title, used) in found {
        let path = known.entry(path).or_insert_with_key(|path| {
            let hidden =
                path.components().any(|part| part.as_os_str().to_string_lossy().starts_with('.'));
            let path = path.canonicalize().ok()?;
            (!hidden && path.is_dir() && !path.starts_with(&temporary) && path.parent().is_some())
                .then_some(path)
        });
        let Some(path) = path else { continue };
        let project = projects.entry(path.clone()).or_insert_with(|| Project {
            path: path.clone(),
            title: folder_name(path),
            used: None,
        });
        if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
            project.title = title;
        }
        project.used = project.used.max(used);
    }
    let mut list: Vec<_> = projects.into_values().collect();
    list.sort_by(|a, b| b.used.cmp(&a.used).then_with(|| a.path.cmp(&b.path)));
    list
}

/// Projects called `query`, or else those whose name contains it.
pub fn matching(projects: &[Project], query: &str) -> Vec<Project> {
    let wanted = query.to_lowercase();
    let pick = |fits: &dyn Fn(&str) -> bool| -> Vec<Project> {
        projects
            .iter()
            .filter(|p| fits(&p.title.to_lowercase()) || fits(&folder_name(&p.path).to_lowercase()))
            .cloned()
            .collect()
    };
    let exact = pick(&|name| name == wanted);
    if exact.is_empty() { pick(&|name| name.contains(&wanted)) } else { exact }
}
