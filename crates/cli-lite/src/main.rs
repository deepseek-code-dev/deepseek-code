//! One in-memory conversation. No Desktop, database or plugin discovery.
use agent::Host;
use anyhow::{bail, ensure, Context, Result};
use deepseek_code_provider_client::Client;
use deepseek_code_provider_config::{Catalog, Overrides};
use serde_json::Value;
use std::env;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

mod agent;
#[cfg(unix)]
mod bash;
mod context;
#[cfg(unix)]
mod prompt;
#[cfg(unix)]
mod tui;

const HELP: &str = "dclite [--data-dir DIR] [--provider ID] [--model [PROVIDER::]MODEL]
       [--ask | --allow-command 'exact Bash command'] [-p 'prompt']
Without -p, open a chat in the terminal. With -p, answer once and exit.
Read config/config.json under DEEPSEEK_CODE_DATA_DIR or ~/.deepseek-code.
Overrides: DC_PROVIDER, DC_MODEL, DC_BASE_URL (or DC_URL), DC_API_KEY.
DC_PROTOCOL sets the protocol of DC_BASE_URL: openai-completions (default),
openai-responses, openai-codex-responses, anthropic-messages, google-generative-ai.
Bash runs as the current user, without a sandbox. Its output goes to the model.
Commands run without asking. --ask confirms each one in the terminal;
--allow-command, with -p, allows only that command, once.";

fn client(
    root: Option<PathBuf>,
    provider: Option<&str>,
    model: Option<&str>,
) -> Result<(Client, String)> {
    let root = root
        .or_else(|| {
            env::var_os("DEEPSEEK_CODE_DATA_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| env::home_dir().map(|dir| dir.join(".deepseek-code")))
        .context("Cannot determine home directory; pass --data-dir")?;
    let mut catalog = Catalog::read(&root)?;
    let default = catalog.default_provider_id.as_deref().or_else(|| {
        catalog
            .providers
            .iter()
            .find(|p| p.is_default)
            .map(|p| p.id.as_str())
    });
    let request =
        Overrides::from_env().select(provider, model, catalog.model.as_deref(), default)?;
    let (i, j) = request.bind(&mut catalog.providers)?;
    let p = &catalog.providers[i];
    let m = &p.models[j];
    let api = match m.api.as_deref() {
        Some(api) if !api.is_empty() => api,
        _ => match p.provider_type.as_str() {
            "openai" => "openai-completions",
            "anthropic" => "anthropic-messages",
            "gemini" => "google-generative-ai",
            _ => bail!("Provider requires a protocol not available in dclite"),
        },
    };
    ensure!(
        !p.base_url.trim().is_empty(),
        "Set DC_BASE_URL for a provider without an explicit base URL"
    );
    let mut client = Client::new(
        &p.base_url,
        m.id.clone(),
        p.api_key.clone().unwrap_or_default(),
        api,
        p.settings.get("builtinId").and_then(Value::as_str),
        request.base_url.is_none(),
    )?;
    client.effort = m.wire_effort(catalog.effort.as_deref());
    client.max_tokens = m.max_tokens;
    client.context_window = m.context_window;
    let name = if p.id == "dc-env" {
        m.id.clone()
    } else {
        format!("{}::{}", p.id, m.id)
    };
    Ok((client, name))
}

/// One prompt from the command line. Any failed or refused call ends the run.
enum OneShot {
    Bypass,
    Ask,
    /// The one command allowed, until it is used.
    Only(Option<String>),
}

impl Host for OneShot {
    fn approve(&mut self, command: &str) -> Result<()> {
        match self {
            Self::Bypass => {
                eprintln!("Bash {command:?}");
                return Ok(());
            }
            Self::Only(allowed) => {
                if let Some(allowed) = allowed.take() {
                    ensure!(allowed == command, "Bash command does not match approval");
                    return Ok(());
                }
            }
            Self::Ask => {}
        }
        ensure!(
            io::stdin().is_terminal() && io::stderr().is_terminal(),
            "Bash denied: no interactive terminal or matching one-use approval"
        );
        eprint!("Run Bash {command:?} and send its output to the model? [y/N] ");
        io::stderr().flush()?;
        let mut reply = String::new();
        io::stdin().read_line(&mut reply)?;
        ensure!(reply.trim().eq_ignore_ascii_case("y"), "Bash denied");
        Ok(())
    }

    fn compacted(&mut self, before: usize, after: usize) {
        eprintln!("Context compressed: about {before} -> {after} tokens");
    }
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let mut allow = None;
    let mut ask = false;
    let mut prompt = None;
    let mut root = None;
    let mut provider = None;
    let mut model = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(());
            }
            "--version" => {
                println!("{} {}", env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--ask" => ask = true,
            "--allow-command" if allow.is_none() => allow = Some(args.next().context(HELP)?),
            "--data-dir" if root.is_none() => {
                root = Some(PathBuf::from(args.next().context(HELP)?))
            }
            "--provider" if provider.is_none() => provider = Some(args.next().context(HELP)?),
            "--model" | "-m" if model.is_none() => model = Some(args.next().context(HELP)?),
            "-p" if prompt.is_none() => prompt = Some(args.next().context(HELP)?),
            _ => bail!(HELP),
        }
    }
    #[cfg(unix)]
    if prompt.is_none()
        && allow.is_none()
        && io::stdin().is_terminal()
        && io::stdout().is_terminal()
    {
        let (model, name) = client(root, provider.as_deref(), model.as_deref())?;
        return tui::run(&model, &name, ask);
    }
    ensure!(!ask || allow.is_none(), HELP);
    let prompt = prompt.filter(|s| !s.trim().is_empty()).context(HELP)?;
    let (model, _) = client(root, provider.as_deref(), model.as_deref())?;
    let mut host = match allow {
        Some(command) => OneShot::Only(Some(command)),
        None if ask => OneShot::Ask,
        None => OneShot::Bypass,
    };
    let answer = agent::turn(&model, &mut Default::default(), prompt, &mut host, 8)?;
    println!(
        "{}",
        answer.replace(|c: char| c.is_control() && c != '\n' && c != '\t', "")
    );
    Ok(())
}
