//! MCP servers of a remote project. The local MCP client stays as it is; a
//! server that talks over its standard streams is started on the host through
//! the shared SSH login. Servers reached by URL are contacted from here.
use super::Project;
use crate::mcp::McpServerConfig;
use anyhow::{Context, Result};
use base64::Engine as _;
use std::path::{Path, PathBuf};

const FILE: &str = "remote-mcp-local.json";

fn file(data_dir: &Path) -> PathBuf {
    crate::data_layout::DataLayout::from_root(data_dir).config_file(FILE)
}

/// Servers the user keeps on this computer, for example because they need the
/// internet and the host has none.
fn kept_local(data_dir: &Path) -> Vec<String> {
    std::fs::read(file(data_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn set_local(data_dir: &Path, server: &str, local: bool) -> Result<()> {
    let mut servers = kept_local(data_dir);
    servers.retain(|known| known != server);
    if local {
        servers.push(server.to_owned());
        servers.sort();
    }
    crate::data_layout::write_config_file(file(data_dir), serde_json::to_string_pretty(&servers)?)?;
    Ok(())
}

/// dcl's own servers control this computer's desktop or browser.
fn own(command: &str) -> bool {
    let command = Path::new(command);
    command.file_stem().is_some_and(|name| name == "dcl")
        || std::env::current_exe().is_ok_and(|exe| exe == command)
}

/// Where a server of this workspace runs: `None` when there is no choice.
pub fn runs_on_host(
    data_dir: &Path,
    workspace: &Path,
    server: &str,
    command: &str,
) -> Option<bool> {
    Project::within(data_dir, workspace)?;
    // A server reached by URL has no command.
    (!command.is_empty() && !own(command)).then(|| !kept_local(data_dir).iter().any(|id| id == server))
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Read by the host from the standard input, so that no value of the
/// environment shows up in its process list.
fn setup(project: &Project, config: &McpServerConfig) -> Result<String> {
    let remote = |text: &str| -> String {
        match project.remote_input(&serde_json::Value::String(text.to_owned())) {
            serde_json::Value::String(text) => text,
            _ => text.to_owned(),
        }
    };
    let mut text = String::new();
    let mut names: Vec<_> = config.env.iter().collect();
    names.sort();
    for (name, value) in names {
        anyhow::ensure!(
            !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
            "The environment variable name {name:?} cannot be used on a remote host"
        );
        text.push_str(&format!("export {name}={}\n", quoted(&remote(value))));
    }
    let directory = config
        .cwd
        .as_ref()
        .map_or_else(|| project.root.clone(), |cwd| remote(&cwd.to_string_lossy()));
    let command = std::iter::once(&config.command)
        .chain(&config.args)
        .map(|word| quoted(&remote(word)))
        .collect::<Vec<_>>()
        .join(" ");
    // A login shell finds what the user installed. What its profile prints
    // must not reach the protocol on the standard output.
    text.push_str(&format!(
        "cd {} || exit 1\nexec 3>&1\nexec \"${{SHELL:-/bin/sh}}\" -lc {} 1>&2\n",
        quoted(&directory),
        quoted(&format!("exec {command} 1>&3 3>&-"))
    ));
    Ok(text)
}

/// The command that starts a server on the host, and what to write to its
/// standard input first. `None` when the server runs on this computer.
pub(crate) async fn launch(
    config: &McpServerConfig,
) -> Result<Option<(tokio::process::Command, Vec<u8>)>> {
    let workspace = match &config.cwd {
        Some(cwd) if cwd.is_absolute() => cwd.clone(),
        _ => std::env::current_dir()?,
    };
    // A directory of its own on this computer says where the server belongs.
    let Some(project) = workspace.ancestors().find_map(Project::of) else {
        return Ok(None);
    };
    let data_dir = project.data_dir().context("Remote project directory")?.to_path_buf();
    if config.transport_name() != "stdio"
        || runs_on_host(&data_dir, &project.local, &config.id, &config.command) != Some(true) {
        return Ok(None);
    }
    let setup = base64::engine::general_purpose::STANDARD.encode(setup(&project, config)?);
    let command = crate::tools::ssh::dev::Host::open(&data_dir, &project.target)?
        .command(r#"exec sh -c 'IFS= read -r s; eval "$(printf %s "$s" | base64 -d)"'"#)
        .await
        .with_context(|| format!("Starting MCP server {} on {}", config.name, project.target))?;
    Ok(Some((command, format!("{setup}\n").into_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(command: &str) -> McpServerConfig {
        serde_json::from_value(serde_json::json!({
            "id":"demo", "name":"demo", "command":command, "args":[], "env":{}, "enabled":true
        }))
        .unwrap()
    }

    #[test]
    fn a_server_runs_on_the_host_unless_it_belongs_here() {
        let data = tempfile::tempdir().unwrap();
        let project = Project::open(data.path(), "box", "/srv/app").unwrap();
        let on_host = |command: &str| runs_on_host(data.path(), &project.local, "demo", command);
        assert_eq!(on_host("npx"), Some(true));
        assert_eq!(on_host("/usr/local/bin/dcl"), None);
        assert_eq!(on_host(""), None);
        set_local(data.path(), "demo", true).unwrap();
        assert_eq!(on_host("npx"), Some(false));
        set_local(data.path(), "demo", false).unwrap();
        assert_eq!(on_host("npx"), Some(true));
        assert_eq!(runs_on_host(data.path(), data.path(), "demo", "npx"), None);
    }

    /// Runs the text with the real shell: quoting, folder, environment, and a
    /// profile that prints must all leave the protocol stream intact.
    #[cfg(unix)]
    #[test]
    fn the_setup_starts_the_server_with_a_clean_output() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(".profile"), "echo profile noise\n").unwrap();
        let root = home.path().join("it's a folder");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let project = Project::open(data.path(), "box", root.to_str().unwrap()).unwrap();
        let mut server = config("sh");
        let script = "pwd; printf '%s|%s' \"$TOKEN\" \"$1\"";
        let inside = project.local.join("a.txt").to_string_lossy().into_owned();
        server.args = ["-c", script, "x", &inside].map(str::to_owned).into();
        server.env.insert("TOKEN".into(), "a'b\n$HOME".into());
        let output = std::process::Command::new("sh")
            .args(["-c", &setup(&project, &server).unwrap()])
            .env("HOME", home.path())
            .env("SHELL", "/bin/sh")
            .output()
            .unwrap();
        let root = root.to_str().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("{root}\na'b\n$HOME|{root}/a.txt")
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("profile noise"));
        server.env.insert("A;rm".into(), String::new());
        assert!(setup(&project, &server).is_err());
    }
}
