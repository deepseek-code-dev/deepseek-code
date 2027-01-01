use anyhow::{bail, ensure, Context, Result};
use deepseek_code_core::{
    db::session_store::Stores,
    native_engine::{
        anthropic_client::{AnthropicClient, AnthropicContent, AnthropicMessage},
        openai_client::{OpenAIClient, OpenAIContent, OpenAIMessage},
        provider_manager::{ApiFormat, ResolvedProvider},
        provider_runtime,
    },
    runtime::RuntimePaths,
    streaming::sse_parser::consume_sse_payloads,
};
use deepseek_code_im::{
    agent_port::{AgentTurnEvent, CallMessage},
    state::{AccountRecord, ImStateStore},
    ImError, ImResult,
};
use deepseek_code_phone::{
    daemon::{self, Command},
    number, Line, Protocol,
};
use futures::{stream::BoxStream, StreamExt};
use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
    sync::Arc,
};

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// Register one project line. No inbound callers are allowed by default.
    Add {
        number: String,
        #[arg(long)]
        project: PathBuf,
        /// Share a snapshot of the project's public PHONE.md with this line's callers.
        #[arg(long)]
        use_phone_md: bool,
        #[arg(long)]
        server: String,
        #[arg(long)]
        username: String,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long,default_value="tls",value_parser=["udp","tcp","tls"])]
        transport: String,
        /// Environment variable NAME, not the password. Otherwise prompt without echo.
        #[arg(long)]
        password_env: Option<String>,
        /// Exact allowed caller ID. Repeat for each caller.
        #[arg(long = "allow-caller", conflicts_with = "accept_anyone")]
        callers: Vec<String>,
        #[arg(long)]
        accept_anyone: bool,
        #[arg(long)]
        allow_outbound: bool,
        #[arg(long)]
        no_recording: bool,
        #[arg(long,default_value="en",value_parser=["zh","en"])]
        language: String,
        /// Additional greeting after the mandatory disclosure.
        #[arg(long, default_value = "")]
        notice: String,
        #[arg(long, default_value_t = 900)]
        max_seconds: u32,
        #[arg(long, default_value_t = 45)]
        silence_seconds: u32,
    },
    List,
    Remove {
        number: String,
    },
    /// Explicitly install and verify local ASR, TTS and the speech worker.
    Setup,
    /// Ask the running IM daemon to dial one destination once.
    Call {
        to: String,
        #[arg(long)]
        from: String,
        #[arg(long, default_value = "")]
        about: String,
        #[arg(long)]
        yes: bool,
    },
    Hangup,
}

// Take an explicit snapshot at configuration time. No caller-controlled paths,
// runtime project discovery, symlinks, hard links, devices or FIFOs.
#[cfg(unix)]
fn public_brief(project: &std::path::Path) -> Result<String> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(project.join("PHONE.md"))
        .context("cannot open project PHONE.md")?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1,
        "expected an unlinked regular PHONE.md file"
    );
    let mut text = String::new();
    file.take(8193).read_to_string(&mut text)?;
    ensure!(text.len() <= 8192, "PHONE.md exceeds 8 KiB");
    Ok(text)
}

#[cfg(not(unix))]
fn public_brief(_: &std::path::Path) -> Result<String> {
    bail!("public phone briefing requires a Unix project directory")
}

pub async fn run(paths: &RuntimePaths, action: &Action) -> Result<()> {
    let dir = crate::im_commands::resolve_im_dir(paths);
    std::fs::create_dir_all(&dir)?;
    let state = ImStateStore::open(dir.join("state.json"))?;
    match action {
        Action::Setup => {
            deepseek_code_phone::setup::setup(&paths.layout().resources_dir("voice")).await?;
            println!("Phone speech assets verified.");
        }
        Action::Add {
            number,
            project,
            use_phone_md,
            server,
            port,
            transport,
            username,
            password_env,
            callers,
            accept_anyone,
            allow_outbound,
            no_recording,
            language,
            notice,
            max_seconds,
            silence_seconds,
        } => {
            let protocol = match transport.as_str() {
                "udp" => Protocol::Udp,
                "tcp" => Protocol::Tcp,
                _ => Protocol::Tls,
            };
            let project = project
                .canonicalize()
                .context("cannot resolve project directory")?;
            let password = if let Some(var) = password_env {
                ensure!(
                    !var.is_empty() && var.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "expected an environment variable name"
                );
                std::env::var(var)
                    .ok()
                    .context("SIP password environment variable is not set")?
            } else {
                ensure!(
                    io::stdin().is_terminal(),
                    "no terminal; provide --password-env NAME"
                );
                crate::server_account::read_hidden("SIP password: ")?
            };
            let line = Line {
                number: number.clone(),
                brief: if *use_phone_md {
                    public_brief(&project)?
                } else {
                    String::new()
                },
                project,
                server: server.clone(),
                port: port.unwrap_or(if protocol == Protocol::Tls {
                    5061
                } else {
                    5060
                }),
                protocol,
                username: username.clone(),
                password,
                callers: callers.clone(),
                anyone: *accept_anyone,
                outbound: *allow_outbound,
                record: !*no_recording,
                language: language.clone(),
                notice: notice.clone(),
                max_seconds: *max_seconds,
                silence_seconds: *silence_seconds,
            };
            line.validate()?;
            let record = AccountRecord {
                channel_id: "phone".into(),
                account_id: number.clone(),
                display_name: None,
                data: serde_json::to_value(line)?,
                updated_at: chrono::Utc::now(),
            };
            let added = state
                .update(|s| {
                    let key = ImStateStore::account_key("phone", number);
                    if s.accounts.contains_key(&key) {
                        return false;
                    }
                    s.accounts.insert(key, record);
                    true
                })
                .await?;
            ensure!(
                added,
                "number already mapped; remove it before adding another project"
            );
            println!("Added {number}. Use dcl im run to receive calls.");
        }
        Action::List => {
            let online = daemon::request(&dir, Command::Status)
                .await
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok());
            for account in state.list_channel_accounts("phone").await {
                let Ok(line) = serde_json::from_value::<Line>(account.data) else {
                    println!("Invalid phone account");
                    continue;
                };
                let status = match &online {
                    None => "daemon offline",
                    Some(ids) if ids.contains(&line.number) => "registered",
                    _ => "not registered",
                };
                println!(
                    "{} → {} · {} · {} · outbound {}",
                    line.number,
                    line.project.display(),
                    line.protocol.name(),
                    status,
                    if line.outbound { "enabled" } else { "disabled" }
                );
            }
        }
        Action::Remove { number } => {
            state
                .remove_account("phone", number)
                .await?
                .context("unknown line")?;
            println!("Removed {number}");
        }
        Action::Hangup => println!("{}", daemon::request(&dir, Command::Hangup).await?),
        Action::Call {
            to,
            from,
            about,
            yes,
        } => {
            number(from)?;
            number(to)?;
            ensure!(
                about.len() <= 512 && !about.chars().any(char::is_control),
                "invalid purpose"
            );
            let account = state
                .get_account("phone", from)
                .await
                .context("unknown line")?;
            ensure!(
                account.data["outbound"] == true,
                "outbound disabled; configure --allow-outbound first"
            );
            eprintln!(
                "Call {to} from {from}. Purpose: {}",
                if about.is_empty() {
                    "general conversation"
                } else {
                    about
                }
            );
            if io::stdin().is_terminal() {
                eprint!("Dial once? [y/N] ");
                io::stderr().flush()?;
                let mut reply = String::new();
                io::stdin().read_line(&mut reply)?;
                if !matches!(reply.trim().to_lowercase().as_str(), "y" | "yes") {
                    bail!("call cancelled")
                }
            } else {
                ensure!(*yes, "non-interactive call requires --yes");
            }
            let session = daemon::request(
                &dir,
                Command::Call {
                    to: to.clone(),
                    from: from.clone(),
                    about: about.clone(),
                },
            )
            .await?;
            println!("Call session: dcl --resume {session}");
        }
    }
    Ok(())
}

pub async fn append(db: Arc<Stores>, id: &str, role: &'static str, text: String) -> ImResult<()> {
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        db.open_session(&id)?
            .write(|tx| tx.append(role, &text).map(|_| ()))
    })
    .await
    .map_err(|e| ImError::Other(e.into()))?
    .map_err(ImError::Other)
}

// Direct text transport, not NativeEngine::chat. No system prompt composition,
// memory, MCP, tool execution, permission manager or generated turn persistence.
pub async fn turn(
    provider: ResolvedProvider,
    system: String,
    history: Vec<CallMessage>,
) -> Result<BoxStream<'static, AgentTurnEvent>> {
    let anthropic = provider.provider.builtin_id.is_none()
        && matches!(provider.provider.api_format, ApiFormat::Anthropic);
    let mut stream = if anthropic {
        let messages = history
            .into_iter()
            .map(|m| AnthropicMessage {
                role: role(m.assistant),
                content: AnthropicContent::Text(m.text),
            })
            .collect();
        AnthropicClient::new()
            .send_message_stream(&provider, messages, Some(&system), vec![], 256)
            .await?
    } else {
        let messages = history
            .into_iter()
            .map(|m| OpenAIMessage {
                role: role(m.assistant),
                content: OpenAIContent::Text(m.text),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            })
            .collect();
        if provider.provider.builtin_id.is_some() {
            provider_runtime::stream(&provider, messages, Some(&system), vec![], 256).await?
        } else {
            OpenAIClient::new()
                .send_message_stream(&provider, messages, Some(&system), vec![], 256)
                .await?
        }
    };
    Ok(Box::pin(async_stream::stream! {
        let mut buffer=String::new();
        while let Some(chunk)=stream.next().await {
            let Ok(chunk)=chunk else {break};
            buffer.push_str(&chunk);
            if buffer.len()>1024*1024 {break}
            let batch=consume_sse_payloads(&buffer);
            buffer=batch.remainder;
            for payload in batch.payloads {
                if payload=="[DONE]" {return}
                let Ok(event)=serde_json::from_str::<serde_json::Value>(&payload) else {continue};
                let text=if anthropic && event["delta"]["type"]=="text_delta" {&event["delta"]["text"]} else {&event["choices"][0]["delta"]["content"]};
                if let Some(s)=text.as_str(){yield AgentTurnEvent::TextDelta(s.into());}
            }
        }
    }))
}

fn role(assistant: bool) -> String {
    if assistant { "assistant" } else { "user" }.into()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn phone_brief_rejects_other_files_and_large_content() -> Result<()> {
        let root = tempfile::tempdir()?;
        let project = root.path().join("project");
        std::fs::create_dir(&project)?;
        let private = root.path().join(".env");
        std::fs::write(&private, "private")?;
        let brief = project.join("PHONE.md");
        assert!(public_brief(&project).is_err());
        std::os::unix::fs::symlink(&private, &brief)?;
        assert!(public_brief(&project).is_err());
        std::fs::remove_file(&brief)?;
        std::fs::hard_link(&private, &brief)?;
        assert!(public_brief(&project).is_err());
        std::fs::remove_file(&brief)?;
        std::fs::write(&brief, [b'a'; 8193])?;
        assert!(public_brief(&project).is_err());
        std::fs::write(&brief, "Open at nine.")?;
        assert_eq!(public_brief(&project)?, "Open at nine.");
        Ok(())
    }
}
