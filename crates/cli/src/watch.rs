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
        watch::{Config, Source, Wake, Watches},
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
        /// Email From domain (upwork = upwork.com) or GitHub event type.
        #[arg(long)]
        filter: Option<String>,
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
    },
    List,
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
        /// Serve signed POST /watch/{name} requests on this loopback address.
        #[arg(long)]
        listen: Option<SocketAddr>,
    },
}

pub async fn run(paths: &RuntimePaths, action: &Action) -> Result<()> {
    let host = Watches::new(paths);
    match action {
        Action::List => print(&host.list()?),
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
            maildir,
            target,
            cron,
            resume_closed,
            merge_seconds,
            interval,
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
                        domain: if domain == "upwork" {
                            "upwork.com".into()
                        } else {
                            domain
                        },
                        maildir: maildir.as_ref().map(std::path::absolute).transpose()?,
                    }
                }
                Kind::File => Source::File {
                    path: target_path()?,
                },
                Kind::Command => Source::Command {
                    executable: target_path()?,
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
            };
            print(&host.create(&paths.open_stores()?, config)?)
        }
        Action::Run { once, listen } => {
            let _lease = host.host_lock()?;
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
    if once {
        host.poll(true).await?;
    }
    loop {
        let (events, wakes) = host.dispatch(&stores, chrono::Utc::now().timestamp())?;
        for event in events {
            println!("{event}");
        }
        for wake in wakes {
            children.spawn(resume(paths.clone(), wake));
        }
        if once {
            while let Some(result) = children.join_next().await {
                let request = result??;
                if let Some(receipt) = host.finish(&stores, &request)? {
                    println!("{receipt}");
                }
            }
            let rows = host.list()?;
            for row in &rows {
                println!("{row}");
            }
            ensure!(
                !rows.iter().any(|r| r["paused"] == false
                    && (r["poll"]["failures"] != 0
                        || (r["queue_id"].is_null() && r["delivery"]["failures"] != 0))),
                "Watch operation failed; retry scheduled"
            );
            return Ok(());
        }
        while let Some(result) = children.try_join_next() {
            if !matches!(result, Ok(Ok(_))) {
                eprintln!("watch: session resume failed; see watch list and session history");
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn resume(paths: RuntimePaths, wake: Wake) -> Result<String> {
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
    Ok(wake.request)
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
