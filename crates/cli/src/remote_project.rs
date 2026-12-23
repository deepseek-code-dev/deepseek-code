//! `dcl --ssh [HOST[:FOLDER]]`: choose a host and a folder there, then start an
//! ordinary session whose project is that folder.
use crate::terminal::picker::{self, Entry, Picker};
use anyhow::{bail, ensure, Context, Result};
use deepseek_code_core::{
    remote_project::{self as remote, Project},
    tools::connections,
};
use std::path::{Path, PathBuf};

/// `host:folder`, where the folder is absolute or relative to the home
/// directory. An IPv6 address needs a saved connection or an alias.
fn split(value: &str) -> (&str, Option<&str>) {
    match value.split_once(':') {
        Some((host, folder)) if !folder.is_empty() => (host, Some(folder)),
        Some((host, _)) => (host, None),
        None => (value, None),
    }
}

fn absolute(home: &str, folder: &str) -> String {
    let home = home.trim_end_matches('/');
    match folder.strip_prefix('~') {
        Some("") => home.to_owned(),
        Some(rest) if rest.starts_with('/') => format!("{home}{rest}"),
        _ if folder.starts_with('/') => folder.to_owned(),
        _ => format!("{home}/{folder}"),
    }
}

/// Named hosts of the user's SSH configuration; patterns are not hosts.
fn aliases(config: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in config.lines() {
        let mut words = line.split_whitespace();
        if words.next().is_some_and(|word| word.eq_ignore_ascii_case("host")) {
            for name in words.filter(|name| !name.contains(['*', '?', '!', '"'])) {
                if !found.iter().any(|known| known == name) {
                    found.push(name.to_owned());
                }
            }
        }
    }
    found
}

fn entry(title: impl Into<String>, detail: impl Into<String>) -> Entry {
    Entry { title: title.into(), detail: detail.into() }
}

fn pick(heading: &str, subtitle: Option<&str>, entries: &[Entry]) -> Result<usize> {
    let picker = Picker {
        heading,
        subtitle,
        entries,
        search: true,
        hint: "Type to search \u{b7} Enter to select \u{b7} Esc to cancel",
        selected: 0,
    };
    picker.run()?.context("Nothing selected")
}

enum Choice {
    Host(String),
    Folder(String, String),
    Add,
}

fn choose_host(data_dir: &Path) -> Result<Choice> {
    loop {
        let mut entries = Vec::new();
        let mut choices = Vec::new();
        for (host, folder) in Project::recent(data_dir, None).into_iter().take(8) {
            entries.push(entry(format!("{host}:{folder}"), "recent folder"));
            choices.push(Choice::Folder(host, folder));
        }
        for saved in connections::list(data_dir, true)? {
            entries.push(entry(&saved.name, format!("{}@{}", saved.username, saved.host).trim_start_matches('@')));
            choices.push(Choice::Host(saved.name));
        }
        let config = dirs::home_dir()
            .and_then(|home| std::fs::read_to_string(home.join(".ssh/config")).ok())
            .unwrap_or_default();
        for name in aliases(&config) {
            if !choices.iter().any(|choice| matches!(choice, Choice::Host(known) if *known == name)) {
                entries.push(entry(&name, "from ~/.ssh/config"));
                choices.push(Choice::Host(name));
            }
        }
        entries.push(entry("Add or edit a host\u{2026}", "opens the /ssh-config panel"));
        choices.push(Choice::Add);
        let chosen = choices.swap_remove(pick("Remote project: choose a host", None, &entries)?);
        if !matches!(chosen, Choice::Add) {
            return Ok(chosen);
        }
        if let Some(result) =
            crate::connection_panel::command("/ssh-config", data_dir, &std::env::current_dir()?)
        {
            result?;
        }
    }
}

async fn choose_folder(data_dir: &Path, host: &str, home: &str) -> Result<String> {
    let recent = Project::recent(data_dir, Some(host));
    if !recent.is_empty() {
        let mut entries: Vec<_> =
            recent.iter().map(|(_, folder)| entry(folder, "recent folder")).collect();
        entries.push(entry("Another folder\u{2026}", ""));
        let index = pick(&format!("{host}: choose a folder"), None, &entries)?;
        if let Some((_, folder)) = recent.into_iter().nth(index) {
            return Ok(folder);
        }
    }
    let mut at = home.to_owned();
    loop {
        let folder = remote::browse(data_dir, host, &at).await?;
        let mut entries = vec![entry("Open this folder", &folder.path)];
        if folder.path != "/" {
            entries.push(entry("..", "parent folder"));
        }
        let first = entries.len();
        entries.extend(folder.folders.iter().map(|name| entry(format!("{name}/"), "")));
        let index = pick(&format!("{host}: choose a folder"), Some(&folder.path), &entries)?;
        let base = folder.path.trim_end_matches('/');
        at = match index {
            0 => return Ok(folder.path),
            _ if index < first => match base.rsplit_once('/') {
                Some((parent, _)) if !parent.is_empty() => parent.to_owned(),
                _ => "/".to_owned(),
            },
            _ => format!("{base}/{}", folder.folders[index - first]),
        };
    }
}

async fn confirm_key(data_dir: &Path, host: &str, interactive: bool) -> Result<()> {
    let Some(key) = remote::unknown_host_key(data_dir, host).await? else {
        return Ok(());
    };
    ensure!(
        interactive,
        "The key of {host} is not known on this computer:\n{key}\nConnect once with ssh, or run dcl --ssh in a terminal, to check and accept it."
    );
    let body = format!("{key}\n\nCompare it with the key of the server. It is remembered after the first login.");
    let picker = Picker {
        heading: &format!("First connection to {host}: is this its key?"),
        subtitle: Some(&body),
        entries: &[entry("No, cancel", ""), entry("Yes, connect", "")],
        search: false,
        hint: "Enter to confirm \u{b7} Esc to cancel",
        selected: 0,
    };
    ensure!(picker.run()? == Some(1), "The host key was not accepted; nothing was sent.");
    Ok(())
}

/// Connects and shows how far the first copy of dcl to the host is.
async fn connect(data_dir: &Path, host: &str) -> Result<String> {
    eprintln!("Connecting to {host}\u{2026}");
    let work = remote::prepare(data_dir, host);
    tokio::pin!(work);
    let live = std::io::IsTerminal::is_terminal(&std::io::stderr());
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(if live { 1 } else { 30 }));
    let mut shown = false;
    loop {
        tokio::select! {
            result = &mut work => {
                if shown && live {
                    eprintln!();
                }
                return result;
            }
            _ = tick.tick() => if let Some((sent, total)) = remote::copy_progress() {
                let mib = |bytes: u64| bytes as f64 / 1_048_576.0;
                let text = format!(
                    "Copying dcl to the host, only needed once per version: {:.1} of {:.1} MiB",
                    mib(sent), mib(total)
                );
                if live {
                    eprint!("\r{text}\x1b[K");
                } else {
                    eprintln!("{text}");
                }
                shown = true;
            }
        }
    }
}

/// Returns the local directory that stands for the chosen folder.
pub(crate) async fn open(data_dir: &Path, value: &str, single: bool) -> Result<PathBuf> {
    let interactive = !single && picker::available();
    let (host, folder) = split(value.trim());
    ensure!(!host.contains(char::is_whitespace), "Invalid host for --ssh: {host}. Put the prompt after the host: dcl --ssh HOST \"prompt\"");
    let (host, folder) = if host.is_empty() {
        ensure!(interactive, "Use --ssh HOST:FOLDER");
        match choose_host(data_dir)? {
            Choice::Folder(host, folder) => (host, Some(folder)),
            Choice::Host(host) => (host, None),
            Choice::Add => bail!("Nothing selected"),
        }
    } else {
        (host.to_owned(), folder.map(str::to_owned))
    };
    confirm_key(data_dir, &host, interactive).await?;
    let home = connect(data_dir, &host).await?;
    let folder = match folder {
        Some(folder) => absolute(&home, &folder),
        None => {
            ensure!(interactive, "Use --ssh {host}:FOLDER");
            choose_folder(data_dir, &host, &home).await?
        }
    };
    // The host resolves links, so one folder is always the same project.
    let folder = remote::browse(data_dir, &host, &folder).await?.path;
    let project = Project::open(data_dir, &host, &folder)?;
    // The skills of the folder are listed from the first screen on.
    remote::refresh(&project.local).await?;
    Ok(project.local)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_and_folders_are_parsed() {
        assert_eq!(split("box"), ("box", None));
        assert_eq!(split("me@box:"), ("me@box", None));
        assert_eq!(split("me@box:~/app"), ("me@box", Some("~/app")));
        for (folder, expected) in [("/srv", "/srv"), ("~", "/home/me"), ("~/a", "/home/me/a"), ("a/b", "/home/me/a/b")] {
            assert_eq!(absolute("/home/me", folder), expected);
        }
        assert_eq!(aliases("Host a b\n  HostName x\nhost *.lan c !d\n# Host e\nHost a"), ["a", "b", "c"]);
    }
}
