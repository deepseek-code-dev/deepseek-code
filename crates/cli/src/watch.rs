use crate::{args::SendModeArg, services::print};
use anyhow::{ensure, Context, Result};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    routing::post,
    Router,
};
use clap::{Subcommand, ValueEnum};
use deepseek_code_core::{
    executable,
    hidden_window::HideWindow,
    runtime::RuntimePaths,
    services::{
        background_sessions,
        input_queue::QueueMode,
        watch::{Config, Limits, Source, Wake, Watches},
    },
};
use ring::hmac;
use serde_json::json;
use std::{net::SocketAddr, path::PathBuf, process::Stdio, time::Duration};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Kind {
    Email,
    Webhook,
    Github,
    Im,
    File,
    Command,
    Schedule,
}

#[derive(Debug, Subcommand)]
pub enum Action {
    /// Record a trigger and snapshot its fixed prompt. Run the host separately.
    Create {
        #[arg(long)]
        name: String,
        #[arg(long, value_enum)]
        source: Kind,
        #[arg(long)]
        session: String,
        #[arg(long)]
        prompt_file: PathBuf,
        #[arg(long, value_enum, default_value_t=SendModeArg::NextTurn)]
        mode: SendModeArg,
        /// Full sender domain (including its subdomains) or GitHub event type.
        #[arg(long)]
        filter: Option<String>,
        /// Give only this trusted command or IMAP reader a Vault field. Repeat for multiple fields.
        #[arg(long, value_name = "KEY=vault://name/field")]
        env: Vec<String>,
        /// Local Maildir instead of IMAP over TLS (DCL_WATCH_IMAP_HOST, USER, PASSWORD).
        #[arg(long)]
        maildir: Option<PathBuf>,
        /// File or directory to observe, or executable that prints event IDs.
        #[arg(long)]
        target: Option<PathBuf>,
        /// Five-field UTC expression, for --source schedule.
        #[arg(long)]
        cron: Option<String>,
        /// Permit starting an idle, closed session to process this exact queued item.
        #[arg(long)]
        resume_closed: bool,
        #[arg(long, default_value_t = 15)]
        merge_seconds: u32,
        /// Source polling interval in seconds.
        #[arg(long, default_value_t = 60)]
        interval: u32,
        /// Maximum new queue admissions per UTC day. Excess signals stay merged.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        max_per_day: Option<u32>,
        /// Minimum seconds between new queue admissions.
        #[arg(long, default_value_t = 0)]
        min_interval: u32,
        /// Pause on this many consecutive polling, delivery or turn failures.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        pause_after_failures: Option<u32>,
    },
    List,
    /// Inspect a rule and its live queue receipt without triggering it.
    Status {
        name: String,
    },
    /// Most recent batches and errors first, without event or prompt contents.
    History {
        name: String,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    Pause {
        name: String,
    },
    Resume {
        name: String,
    },
    Delete {
        name: String,
    },
    /// Submit a local event ID, never message content.
    Emit {
        name: String,
        #[arg(long)]
        id: String,
    },
    /// Host the watches in the foreground. Prints JSON lines for admissions and results.
    Run {
        /// Poll once, dispatch due batches, then exit.
        #[arg(long, conflicts_with = "listen")]
        once: bool,
        /// Prompt locally to unlock a passphrase Vault for this process only.
        #[arg(long)]
        unlock_vault: bool,
        /// Serve signed POST /watch/{name} requests on this loopback address.
        #[arg(long)]
        listen: Option<SocketAddr>,
    },
}

pub async fn run(paths: &RuntimePaths, action: &Action) -> Result<()> {
    let host = Watches::new(paths);
    match action {
        Action::List => print(&host.list(&paths.open_stores()?)?),
        Action::Status { name } => print(&host.status(&paths.open_stores()?, name)?),
        Action::History { name, limit } => {
            print(&host.history(&paths.open_stores()?, name, *limit as usize)?)
        }
        Action::Pause { name } => print(&host.pause(name, true)?),
        Action::Resume { name } => print(&host.pause(name, false)?),
        Action::Delete { name } => {
            host.delete(name)?;
            print(&json!({"deleted":name}))
        }
        Action::Emit { name, id } => print(&json!({"accepted":host.emit(name,id)?})),
        Action::Create {
            name,
            source,
            session,
            prompt_file,
            mode,
            filter,
            env,
            maildir,
            target,
            cron,
            resume_closed,
            merge_seconds,
            interval,
            max_per_day,
            min_interval,
            pause_after_failures,
        } => {
            ensure!(
                filter.is_none() || matches!(source, Kind::Github | Kind::Email),
                "--filter requires email or github"
            );
            ensure!(
                maildir.is_none() || matches!(source, Kind::Email),
                "--maildir requires email"
            );
            ensure!(
                target.is_none() || matches!(source, Kind::Command | Kind::File),
                "--target requires command or file"
            );
            ensure!(
                cron.is_none() || matches!(source, Kind::Schedule),
                "--cron requires schedule"
            );
            let target_path = || {
                std::path::absolute(target.as_ref().context("Missing --target")?)
                    .map_err(anyhow::Error::from)
            };
            ensure!(
                env.is_empty() || matches!(source, Kind::Command | Kind::Email),
                "--env requires command or IMAP"
            );
            let mut fields = std::collections::BTreeMap::new();
            for mapping in env {
                let (key, value) = mapping
                    .split_once('=')
                    .context("Expected KEY=vault://name/field")?;
                ensure!(
                    fields.insert(key.to_owned(), value.to_owned()).is_none(),
                    "Duplicate --env key"
                );
            }
            let source = match source {
                Kind::Github => Source::Github {
                    event: filter.clone(),
                },
                Kind::Webhook => Source::Webhook,
                Kind::Im => Source::Im,
                Kind::Email => {
                    let domain = filter
                        .as_ref()
                        .context("Missing --filter DOMAIN")?
                        .to_ascii_lowercase();
                    Source::Email {
                        domain,
                        maildir: maildir.as_ref().map(std::path::absolute).transpose()?,
                        env: fields,
                    }
                }
                Kind::File => Source::File {
                    path: target_path()?,
                },
                Kind::Command => Source::Command {
                    executable: target_path()?,
                    env: fields,
                },
                Kind::Schedule => Source::Schedule {
                    cron: cron.clone().context("Missing --cron")?,
                },
            };
            let config = Config {
                name: name.clone(),
                source,
                session: session.clone(),
                mode: match mode {
                    SendModeArg::NextTurn => QueueMode::NextTurn,
                    SendModeArg::Steer => QueueMode::Steer,
                },
                prompt: std::fs::read_to_string(prompt_file)
                    .context("Cannot read --prompt-file")?,
                resume_closed: *resume_closed,
                merge_seconds: *merge_seconds,
                interval: *interval,
                limits: Limits {
                    max_per_day: *max_per_day,
                    min_interval: *min_interval,
                    pause_after_failures: *pause_after_failures,
                },
            };
            print(&host.create(&paths.open_stores()?, config)?)
        }
        Action::Run {
            once,
            listen,
            unlock_vault,
        } => {
            let _lease = host.host_lock()?;
            if *unlock_vault {
                crate::vault_panel::unlock_for_watch(paths)?;
            }
            let listener = if let Some(address) = listen {
                ensure!(
                    address.ip().is_loopback(),
                    "Watch HTTP listener must use loopback"
                );
                Some(tokio::net::TcpListener::bind(address).await?)
            } else {
                None
            };
            tokio::select! {
                result = drive(paths,&host,*once) => result,
                result = serve(host.clone(),listener) => result,
                result = poll(&host), if !once => result,
                _ = crate::signals::interrupted() => Ok(()),
            }
        }
    }
}

// A slow IMAP server must not hold up dispatch of already accepted push events.
async fn poll(host: &Watches) -> Result<()> {
    loop {
        host.poll(false).await?;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn drive(paths: &RuntimePaths, host: &Watches, once: bool) -> Result<()> {
    let stores = paths.open_stores()?;
    let mut children = tokio::task::JoinSet::new();
    let mut resuming = std::collections::BTreeSet::new();
    if once {
        host.poll(true).await?;
    }
    loop {
        let (events, wakes) = host.dispatch(&stores, chrono::Utc::now().timestamp())?;
        for event in events {
            println!("{event}");
        }
        for wake in wakes {
            if resuming.insert(wake.request.clone()) {
                let paths = paths.clone();
                children.spawn(async move {
                    let success = resume(paths, &wake).await.is_ok();
                    (wake.request, success)
                });
            }
        }
        let mut failed = false;
        while let Some(result) = if once {
            children.join_next().await
        } else {
            children.try_join_next()
        } {
            let (request, success) = result?;
            resuming.remove(&request);
            if let Some(receipt) = host.finish(&stores, &request, success)? {
                println!("{receipt}");
            }
            failed |= !success;
        }
        if once {
            let rows = host.list(&stores)?;
            for row in &rows {
                println!("{row}");
            }
            ensure!(
                !failed
                    && !rows
                        .iter()
                        .any(|r| (r["paused"] == false || r["reason"] != "paused")
                            && (r["poll"]["failures"] != 0
                                || r["delivery"]["failures"] != 0
                                || r["reason"] == "turn_failed")),
                "Watch operation failed; see watch status and history"
            );
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn resume(paths: RuntimePaths, wake: &Wake) -> Result<()> {
    // This private role claims a scheduled queue item, never a positional prompt.
    let mut child = tokio::process::Command::new(executable::private()?);
    background_sessions::strip_internal_env(&mut child);
    child.env_remove(background_sessions::CHILD_API_KEY_ENV);
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("DCL_WATCH_")
        {
            child.env_remove(key);
        }
    }
    let status = child
        .hide_window()
        .arg("--data-dir")
        .arg(paths.data_dir)
        .args([
            "--resume",
            &wake.session,
            "--print",
            "--no-interactive",
            "--watch-request",
            &wake.request,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await?;
    ensure!(
        status.success(),
        "Watch resume failed for {}; check session history",
        wake.session
    );
    Ok(())
}

async fn serve(host: Watches, listener: Option<tokio::net::TcpListener>) -> Result<()> {
    let Some(listener) = listener else {
        return std::future::pending().await;
    };
    println!("{}", json!({"listening":listener.local_addr()?}));
    let app = Router::new()
        .route("/watch/{name}", post(receive))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(host);
    axum::serve(listener, app).await?;
    Ok(())
}

async fn receive(
    State(host): State<Watches>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let key = format!(
        "DCL_WATCH_SECRET_{}",
        name.replace('-', "_").to_ascii_uppercase()
    );
    let Ok(secret) = std::env::var(key) else {
        return StatusCode::UNAUTHORIZED;
    };
    let result = host.receive(&name, |source| {
        signed_event(source, &headers, &body, secret.as_bytes())
    });
    match result {
        Ok(true) => StatusCode::ACCEPTED,
        Ok(false) => StatusCode::OK,
        Err(_) => StatusCode::FORBIDDEN,
    }
}

fn signed_event(
    source: &Source,
    headers: &HeaderMap,
    body: &[u8],
    secret: &[u8],
) -> Result<String> {
    ensure!(!secret.is_empty(), "Missing watch secret");
    let signature = headers
        .get("x-hub-signature-256")
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.strip_prefix("sha256="))
        .context("Missing signature")?;
    ensure!(
        signature.len() == 64 && signature.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid signature"
    );
    let mut tag = [0; 32];
    for (pair, byte) in signature.as_bytes().chunks_exact(2).zip(&mut tag) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair)?, 16)?;
    }
    hmac::verify(&hmac::Key::new(hmac::HMAC_SHA256, secret), body, &tag)
        .map_err(|_| anyhow::anyhow!("Invalid signature"))?;
    match source {
        Source::Github { event } => {
            if let Some(wanted) = event {
                ensure!(
                    headers
                        .get("x-github-event")
                        .is_some_and(|v| v == wanted.as_str()),
                    "Ignored event"
                );
            }
            // The delivery header is not signed. Deduplicate on the signed body instead.
            Ok(signature.to_ascii_lowercase())
        }
        Source::Webhook | Source::Im => {
            let value: serde_json::Value = serde_json::from_slice(body)?;
            Ok(value["id"]
                .as_str()
                .context("Missing event id")?
                .to_string())
        }
        _ => anyhow::bail!("Not a push source"),
    }
}
