//! `dcl --ssh [HOST[:FOLDER]]`: choose a host and a folder there, then start an
//! ordinary session whose project is that folder.
use crate::terminal::picker::{self, Browser, Entry, Picker};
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

fn entry(title: impl Into<String>, detail: impl Into<String>) -> Entry {
    Entry { title: title.into(), detail: detail.into() }
}

fn list<'a>(heading: &'a str, subtitle: Option<&'a str>, entries: &'a [Entry]) -> Picker<'a> {
    Picker {
        heading,
        subtitle,
        entries,
        search: true,
        hint: "Type to search \u{b7} Enter to select \u{b7} Esc to cancel",
        selected: 0,
    }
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
        for name in remote::ssh_aliases() {
            if !choices.iter().any(|choice| matches!(choice, Choice::Host(known) if *known == name)) {
                entries.push(entry(&name, "from ~/.ssh/config"));
                choices.push(Choice::Host(name));
            }
        }
        entries.push(entry("Add or edit a host\u{2026}", "opens the /ssh-config panel"));
        choices.push(Choice::Add);
        let picked = list("Remote project: choose a host", None, &entries).run()?;
        let chosen = choices.swap_remove(picked.context("Nothing selected")?);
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
    let heading = format!("{host}: choose a folder");
    let mut browser = Browser::enter()?;
    let recent = Project::recent(data_dir, Some(host));
    if !recent.is_empty() {
        let mut entries: Vec<_> =
            recent.iter().map(|(_, folder)| entry(folder, "recent folder")).collect();
        entries.push(entry("Another folder\u{2026}", ""));
        let index = browser
            .pick(&list(&heading, None, &entries))?
            .context("Nothing selected")?;
        if let Some((_, folder)) = recent.into_iter().nth(index) {
            return Ok(folder);
        }
    }
    let opening = |at: &str| format!("Opening {at}\u{2026}");
    let mut folder = browser
        .wait(&opening(home), remote::browse(data_dir, host, home))
        .await?
        .context("Nothing selected")??;
    let mut failed = None;
    loop {
        let mut entries = vec![entry("Open this folder", &folder.path)];
        if folder.path != "/" {
            entries.push(entry("..", "parent folder"));
        }
        let first = entries.len();
        entries.extend(folder.folders.iter().map(|name| entry(format!("{name}/"), "")));
        let subtitle = failed.take().unwrap_or_else(|| folder.path.clone());
        let picker = list(&heading, Some(&subtitle), &entries);
        let index = browser.pick(&picker)?.context("Nothing selected")?;
        let base = folder.path.trim_end_matches('/');
        let at = match index {
            0 => return Ok(folder.path),
            _ if index < first => match base.rsplit_once('/') {
                Some((parent, _)) if !parent.is_empty() => parent.to_owned(),
                _ => "/".to_owned(),
            },
            _ => format!("{base}/{}", folder.folders[index - first]),
        };
        // A folder that cannot be opened leaves the list as it was.
        match browser
            .wait(&opening(&at), remote::browse(data_dir, host, &at))
            .await?
            .context("Nothing selected")?
        {
            Ok(opened) => folder = opened,
            Err(error) => failed = Some(format!("{}\nCannot open {at}: {error:#}", folder.path)),
        }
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

/// One line that fits the terminal: a wrapped line could not be drawn over.
fn copy_text(sent: u64, total: u64, speed: Option<f64>, width: usize) -> String {
    let mib = |bytes: u64| bytes as f64 / 1_048_576.0;
    let percent = (sent.min(total) * 100).checked_div(total).unwrap_or(0);
    let rate = match speed.filter(|speed| *speed >= 1024.0) {
        Some(speed) => {
            let left = (total.saturating_sub(sent) as f64 / speed).ceil() as u64;
            let left = match left {
                0..=99 => format!("{left} s"),
                _ => format!("{} min", left.div_ceil(60)),
            };
            format!(" \u{b7} {:.1} MiB/s, {left} left", speed / 1_048_576.0)
        }
        None => String::new(),
    };
    let text = format!(
        "Copying dcl to the host: {percent}% ({:.1} of {:.1} MiB){rate} \u{b7} Ctrl+C to cancel",
        mib(sent),
        mib(total)
    );
    crate::terminal::input::editor::clipped(&text, width)
}

/// What is copied, how and where to, and how to put it there another way.
fn copy_help(plan: &remote::CopyPlan, host: &str) -> String {
    let program = plan.program.display();
    let path = &plan.path;
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    format!(
        "\n{host} has no dcl that can serve this version, so dcl copies itself there, once for each version of its source code.\n\
         \x20 What:  {program} (dcl {}, {}), compressed\n\
         \x20 How:   through this SSH login; the host downloads nothing. A copy that stops continues next time.\n\
         \x20 Where: {host}:~/{path}\n\
         \x20 Slow?  Press Ctrl+C and put the same file there in any faster way, then connect again. For example:\n\
         \x20   scp {program} {host}:dcl-copy\n\
         \x20   ssh {host} 'mkdir -p ~/{folder} && install -m 700 dcl-copy ~/{path} && rm dcl-copy'\n\
         \x20 A dcl {} installed on the host itself (on its PATH) also works.\n",
        crate::VERSION,
        plan.platform,
        env!("CARGO_PKG_VERSION"),
    )
}

/// Connects and shows how far the first copy of dcl to the host is.
async fn connect(data_dir: &Path, host: &str) -> Result<String> {
    eprintln!("Connecting to {host}\u{2026}");
    let work = remote::prepare(data_dir, host);
    tokio::pin!(work);
    let live = std::io::IsTerminal::is_terminal(&std::io::stderr());
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(if live { 1 } else { 30 }));
    let mut shown = false;
    let mut explained = false;
    // The first bytes only fill the pipe, so the speed counts recent seconds.
    let mut recent = std::collections::VecDeque::new();
    loop {
        tokio::select! {
            result = &mut work => {
                if shown && live {
                    eprintln!();
                }
                return result;
            }
            _ = tick.tick() => {
                if let Some(plan) = remote::copy_plan().filter(|_| !explained) {
                    eprintln!("{}", copy_help(&plan, host));
                    eprintln!("Compressing dcl\u{2026}");
                    explained = true;
                }
                let Some((sent, total)) = remote::copy_progress() else { continue };
                let now = tokio::time::Instant::now();
                recent.push_back((now, sent));
                if recent.len() > 10 {
                    recent.pop_front();
                }
                let (since, from) = recent[0];
                let seconds = now.duration_since(since).as_secs_f64();
                let speed = (seconds > 2.0).then(|| sent.saturating_sub(from) as f64 / seconds);
                if live {
                    let width = usize::from(crate::terminal::size().0.saturating_sub(1));
                    eprint!("\r{}\x1b[K", copy_text(sent, total, speed, width));
                } else {
                    eprintln!("{}", copy_text(sent, total, speed, usize::MAX));
                }
                shown = true;
            }
        }
    }
}

/// Returns the local directory that stands for the chosen folder. Ctrl+C stops
/// at any step; what was copied to the host stays there for the next time.
pub(crate) async fn open(data_dir: &Path, value: &str, single: bool) -> Result<PathBuf> {
    tokio::select! {
        result = open_folder(data_dir, value, single) => result,
        _ = crate::signals::interrupted() => {
            if remote::copy_plan().is_some() {
                eprintln!();
                bail!("Cancelled. The next connection continues the copy where it stopped.");
            }
            bail!("Cancelled")
        }
    }
}

async fn open_folder(data_dir: &Path, value: &str, single: bool) -> Result<PathBuf> {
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
    Ok(remote::open(data_dir, &host, &folder).await?.local)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_shows_a_percentage_and_stays_on_one_line() {
        let total = 60 * 1_048_576;
        let text = copy_text(total / 4, total, None, usize::MAX);
        assert!(text.contains(" 25% (15.0 of 60.0 MiB)"), "{text}");
        assert_eq!(
            copy_text(total / 4, total, None, 28),
            "Copying dcl to the host: 25%"
        );
        assert!(copy_text(total + 1, total, None, usize::MAX).contains(" 100% "));
        assert!(copy_text(0, 0, None, usize::MAX).contains(" 0% "));
        let mib = 1_048_576.0;
        let text = copy_text(total / 4, total, Some(mib), usize::MAX);
        assert!(text.contains("1.0 MiB/s, 45 s left"), "{text}");
        let text = copy_text(total / 4, total, Some(mib / 4.0), usize::MAX);
        assert!(text.contains("3 min left"), "{text}");
    }

    #[test]
    fn the_copy_says_what_goes_where_and_how_to_do_it_by_hand() {
        let plan = remote::CopyPlan {
            program: "/usr/local/bin/dcl".into(),
            path: ".deepseek-code/remote-agent/abc/dcl".into(),
            platform: "Linux x86_64".into(),
        };
        let text = copy_help(&plan, "me@box");
        for part in [
            "me@box:~/.deepseek-code/remote-agent/abc/dcl\n",
            "scp /usr/local/bin/dcl me@box:dcl-copy\n",
            "mkdir -p ~/.deepseek-code/remote-agent/abc && install -m 700 dcl-copy ~/.deepseek-code/remote-agent/abc/dcl",
        ] {
            assert!(text.contains(part), "{text}");
        }
    }

    #[test]
    fn hosts_and_folders_are_parsed() {
        assert_eq!(split("box"), ("box", None));
        assert_eq!(split("me@box:"), ("me@box", None));
        assert_eq!(split("me@box:~/app"), ("me@box", Some("~/app")));
        for (folder, expected) in [("/srv", "/srv"), ("~", "/home/me"), ("~/a", "/home/me/a"), ("a/b", "/home/me/a/b")] {
            assert_eq!(absolute("/home/me", folder), expected);
        }
    }
}
