/// The `@` word being typed at the end of the prompt, if any.
pub(super) fn mention(text: &str) -> Option<&str> {
    let word = text.rsplit(char::is_whitespace).next()?;
    word.strip_prefix('@')
}

/// Files for an `@` mention: path prefix, then file name prefix, then
/// substring; shallower paths first within each, so `src/` leads `src/...`.
pub(super) fn mention_matches(files: &[String], query: &str) -> Vec<(String, String)> {
    let query = query.to_lowercase();
    let mut found: Vec<(u8, usize, &String)> = files
        .iter()
        .filter_map(|file| {
            let lower = file.to_lowercase();
            let name = lower
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(&lower);
            let rank = if lower.starts_with(&query) {
                0
            } else if name.starts_with(&query) {
                1
            } else if lower.contains(&query) {
                2
            } else {
                return None;
            };
            Some((rank, file.trim_end_matches('/').matches('/').count(), file))
        })
        .collect();
    found.sort();
    found
        .into_iter()
        .take(50)
        .map(|(_, _, file)| (format!("@{file}"), String::new()))
        .collect()
}

pub(crate) fn matches(commands: &[(String, String)], text: &str) -> Vec<usize> {
    if !text.starts_with('/') || text.chars().any(char::is_whitespace) {
        return Vec::new();
    }
    let query = text.trim_start_matches('/').to_lowercase();
    let mut found: Vec<_> = commands
        .iter()
        .enumerate()
        .filter_map(|(i, (name, description))| {
            let name = name.to_lowercase();
            let mut letters = name.chars();
            let rank = if name == text.to_lowercase() {
                0
            } else if name.starts_with(&format!("/{query}")) {
                1
            } else if name
                .split(['-', '_'])
                .skip(1)
                .any(|word| word.starts_with(&query))
            {
                // A word inside the name: `/auto-mode-setup` for `mo`.
                2
            } else if name.contains(&query) {
                3
            } else if name[1..].chars().next() == query.chars().next()
                && query.chars().all(|wanted| letters.any(|ch| ch == wanted))
            {
                // Letters in order from the first one: `/memory` for `mo`.
                4
            } else if description.to_lowercase().contains(&query) {
                5
            } else {
                return None;
            };
            // As in the reference CLI: a bare `/` lists commands alphabetically;
            // a typed prefix puts the shortest names first (`/copy` before
            // `/config`).
            let length = if query.is_empty() { 0 } else { name.len() };
            Some((rank, length, name, i))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, _, _, index)| index).collect()
}

/// Completion for the words after `/model` and `/provider`. The candidate is
/// the whole command line, so accepting it keeps what was already typed and
/// only refresh subcommands and saved provider IDs are offered.
pub(crate) fn argument_matches(text: &str, provider_ids: &[String]) -> Vec<(String, String)> {
    let Some((command, rest)) = text.split_once(char::is_whitespace) else {
        return Vec::new();
    };
    let rest = rest.trim_start();
    let subcommands: &[(&str, &str)] = match command {
        "/model" => &[
            ("list", "List the provider's models"),
            ("refresh", "Refresh the provider's model list"),
        ],
        "/provider" => &[
            ("add", "Save a provider"),
            ("edit", "Edit a saved provider"),
            ("list", "List saved providers"),
            ("refresh", "Refresh a saved provider's model list"),
        ],
        _ => return Vec::new(),
    };
    let Some((subcommand, tail)) = rest.split_once(char::is_whitespace) else {
        // Still typing the first word after the command.
        return subcommands
            .iter()
            .filter(|(name, _)| name.starts_with(rest))
            .map(|(name, description)| (format!("{command} {name}"), (*description).to_owned()))
            .collect();
    };
    if command != "/provider" || subcommand != "refresh" {
        return Vec::new();
    }
    let tail = tail.trim_start();
    if tail.contains(char::is_whitespace) {
        return Vec::new();
    }
    provider_ids
        .iter()
        .filter(|id| id.starts_with(tail))
        .map(|id| (format!("/provider refresh {id}"), "Saved provider".to_owned()))
        .collect()
}
