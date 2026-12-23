//! `/lsp` and `dcl lsp`: language server status and opt-in managed installs.
use anyhow::{bail, Context, Result};
use deepseek_code_core::services::{runtime_status::LspPool, session_worker};
use deepseek_code_core::tools::lsp_servers;
use serde_json::Value;
use std::path::Path;

async fn status_text(
    workspace: &Path,
    plugin_servers: &[Value],
    session: Option<&crate::session::Session>,
) -> Result<String> {
    let rows = lsp_servers::health(workspace).await;
    let scope = if let Some(session) = session {
        let worker = session_worker::runtime_status(&session.paths.data_dir, &session.id).await;
        if let Some(pool) = worker.tools.and_then(|tools| tools.lsp_pool) {
            return Ok(render_status(
                workspace,
                plugin_servers,
                &rows,
                "Session worker",
                &pool,
            ));
        }
        "Frontend only (session worker not observed)"
    } else {
        "This process"
    };
    let pool = deepseek_code_core::tools::lsp_status(&workspace.to_string_lossy()).await?;
    Ok(render_status(
        workspace,
        plugin_servers,
        &rows,
        scope,
        &serde_json::from_value(pool)?,
    ))
}

fn render_status(
    workspace: &Path,
    plugin_servers: &[Value],
    rows: &[Value],
    scope: &str,
    pool: &LspPool,
) -> String {
    let mut text = String::from(
        "Language servers (used by the LSP tool for definitions, references and diagnostics)\n",
    );
    for row in rows {
        let name = row["name"].as_str().unwrap_or_default();
        let server = row["server"].as_str().unwrap_or_default();
        if row["health"] == "broken" {
            let detail = row["detail"].as_str().unwrap_or("version check failed");
            let path = row["path"].as_str().unwrap_or_default();
            text.push_str(&format!(
                "  ✗ {name:<22} {server:<28} broken: {path} · {detail}\n"
            ));
        } else if let Some(path) = row["path"].as_str() {
            let state = if row["health"] == "ready" {
                "ready"
            } else {
                "found"
            };
            text.push_str(&format!("  ✓ {name:<22} {server:<28} {state}: {path}\n"));
        } else {
            text.push_str(&format!(
                "  \u{2717} {name:<22} {server:<28} not installed \u{b7} {}\n",
                row["install"].as_str().unwrap_or_default()
            ));
        }
    }
    let plugins: Vec<&Value> = plugin_servers.iter().collect();
    if !plugins.is_empty() {
        text.push_str("From plugins:\n");
        for server in plugins {
            let extensions = server["extensionToLanguage"]
                .as_object()
                .map(|map| map.keys().cloned().collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            let command = server["command"].as_str().unwrap_or_default();
            let found = lsp_servers::resolve_command(command, workspace).is_some();
            text.push_str(&format!(
                "  {} {:<48} {command:<28} {extensions}\n",
                if found { "\u{2713}" } else { "\u{2717}" },
                server["name"].as_str().unwrap_or_default().trim_start_matches("deepseek-code:"),
            ));
        }
    }
    text.push_str(&format!(
        "{scope}: {} server limit, {}s idle timeout{}\n",
        pool.max_servers,
        pool.idle_timeout_seconds,
        if pool.low_memory {
            ", low memory: retiring idle servers"
        } else {
            ""
        },
    ));
    for (index, server) in pool.servers.iter().enumerate() {
        let memory = server
            .memory_bytes
            .map(|bytes| format!(", {} MiB RSS", bytes / 1_048_576))
            .unwrap_or_default();
        text.push_str(&format!(
            "  LSP {} · pid {} · {}{}{} · idle {}s\n",
            index + 1,
            server.pid.map_or_else(|| "-".into(), |pid| pid.to_string()),
            server.state,
            if server.indexing { ", indexing" } else { "" },
            memory,
            server.idle_seconds,
        ));
    }
    if let Ok(dir) = lsp_servers::install_dir() {
        text.push_str(&format!("Managed installs: {}", dir.display()));
    }
    text
}

/// The confirmation question for installing `language`.
pub fn install_question(language: &lsp_servers::Language) -> Result<String> {
    if !lsp_servers::can_install(language) {
        bail!(
            "{} ({}) cannot be installed automatically; install it with: {}",
            language.name,
            language.command,
            lsp_servers::install_hint(language)
        );
    }
    Ok(format!(
        "Install {} for {}?\n  This {}.\n  Location: {}\nContinue? [y/N]",
        language.command,
        language.name,
        lsp_servers::install_description(language),
        lsp_servers::install_dir()?.display()
    ))
}

pub fn language(id: &str) -> Result<&'static lsp_servers::Language> {
    lsp_servers::by_id(id).with_context(|| {
        let ids: Vec<_> = lsp_servers::LANGUAGES.iter().map(|language| language.id).collect();
        format!("Unknown language '{id}'; choose one of: {}", ids.join(", "))
    })
}

pub async fn install(language: &lsp_servers::Language) -> Result<()> {
    let started = std::time::Instant::now();
    crate::terminal::print_recorded(&format!("Installing {} for {}... (Ctrl+C to cancel)", language.command, language.name))?;
    let launch = tokio::select! {
        result = lsp_servers::install(language, &|line: &str| { let _ = crate::terminal::print_recorded(&format!("  {line}")); }) => result?,
        _ = crate::signals::interrupted() => bail!("Installation cancelled"),
    };
    crate::terminal::print_recorded(&format!("Installed {} ({:.1}s).\n  Command: {}\n  Use /lsp list to check availability.\n", language.name, started.elapsed().as_secs_f64(), launch.command.display()))?;
    Ok(())
}

fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes" | "1")
}

/// `/lsp [status] | /lsp install LANGUAGE` in the REPL.
pub async fn handle(
    line: &str,
    session: &crate::session::Session,
    input: &mut crate::terminal::input::TerminalInput,
) -> Result<bool> {
    let mut words = line.split_whitespace();
    if words.next() != Some("/lsp") {
        return Ok(false);
    }
    match (words.next(), words.next()) {
        (None | Some("status" | "list"), None) => {
            let context = crate::services::context(&session.paths)?;
            let plugins = deepseek_code_core::services::plugins::all_language_servers(&context)?;
            let text = status_text(&session.workspace, &plugins, Some(session)).await?;
            crate::terminal::print_recorded(&text)?;
        }
        (Some("install"), Some(id)) => {
            let language = language(id)?;
            let question = install_question(language)?;
            let (details, prompt) = question.rsplit_once('\n').unwrap();
            crate::terminal::print_recorded(details)?;
            let answer = input.read_answer(&format!("{prompt} ")).await?.unwrap_or_default();
            if is_yes(&answer) {
                install(language).await?;
            } else {
                crate::terminal::print_recorded("Not installed.")?;
            }
        }
        _ => bail!("Usage: /lsp [status] | /lsp install LANGUAGE"),
    }
    Ok(true)
}

/// `dcl lsp [status] | dcl lsp install LANGUAGE [--yes]`.
pub async fn command(paths: &deepseek_code_core::runtime::RuntimePaths, workspace: &Path, action: Option<&str>, id: Option<&str>, yes: bool) -> Result<()> {
    match (action, id) {
        (None | Some("status" | "list"), None) => {
            let context = crate::services::context(paths)?;
            let plugins = deepseek_code_core::services::plugins::all_language_servers(&context)?;
            let text = status_text(workspace, &plugins, None).await?;
            command_println!("{}", text);
            Ok(())
        }
        (Some("install"), Some(id)) => {
            let language = language(id)?;
            let question = install_question(language)?;
            if !yes {
                use std::io::{BufRead, IsTerminal, Write};
                anyhow::ensure!(std::io::stdin().is_terminal(), "Pass --yes to install without a terminal");
                eprint!("{question} ");
                crate::terminal_output::stderr().flush()?;
                let mut answer = String::new();
                std::io::stdin().lock().read_line(&mut answer)?;
                if !is_yes(&answer) {
                    crate::terminal::print_recorded("Not installed.")?;
                    return Ok(());
                }
            }
            install(language).await
        }
        _ => bail!("Usage: dcl lsp [status] | dcl lsp install LANGUAGE [--yes]"),
    }
}

#[test]
fn lsp_status_distinguishes_broken_shims_and_live_processes() {
    use serde_json::json;
    let rows = [
        json!({"name":"Rust", "server":"rust-analyzer", "path":"/bin/shim", "health":"broken", "detail":"component missing"}),
        json!({"name":"Python", "server":"pylsp", "path":"/bin/pylsp", "health":"found"}),
    ];
    let pool = json!({"servers":[{"command":"pylsp","pid":123,"state":"busy","memory_bytes":3145728,
        "idle_seconds":0,"indexing":true}],"low_memory":true,"max_servers":2,"idle_timeout_seconds":10});
    let pool = serde_json::from_value(pool).unwrap();
    let text = render_status(Path::new("."), &[], &rows, "Session worker", &pool);
    for expected in [
        "✗ Rust",
        "broken: /bin/shim",
        "component missing",
        "found: /bin/pylsp",
        "Session worker: 2 server limit",
        "pid 123",
        "busy, indexing, 3 MiB RSS",
        "low memory",
        "10s idle timeout",
    ] {
        assert!(text.contains(expected), "{text}");
    }
}
