use super::*;
use crate::hidden_window::HideWindow;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};

impl Source {
    pub(super) fn push_only(&self) -> bool {
        matches!(self, Self::Webhook | Self::Github { .. } | Self::Im)
    }

    pub(super) fn initial(&self) -> Result<Value> {
        match self {
            Self::File { path } => fingerprint(path),
            Self::Schedule { cron } => next(cron),
            Self::Email { domain, .. } => {
                ensure!(
                    domain.contains('.')
                        && domain
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)),
                    "Expected a sender domain"
                );
                Ok(Value::Null)
            }
            Self::Command { executable } => {
                ensure!(
                    executable.is_absolute() && executable.is_file(),
                    "Expected an absolute executable file"
                );
                Ok(json!(true))
            }
            _ => Ok(json!(true)),
        }
    }

    pub(super) async fn poll(&self, cursor: &Value) -> Result<(Value, Vec<String>)> {
        let mut ids = Vec::new();
        let updated = match self {
            Self::File { path } => {
                let value = fingerprint(path)?;
                if &value != cursor {
                    ids.push(Uuid::new_v4().to_string());
                }
                value
            }
            Self::Schedule { cron }
                if cursor
                    .as_i64()
                    .is_some_and(|due| due <= Utc::now().timestamp()) =>
            {
                ids.push(cursor.to_string());
                next(cron)?
            }
            Self::Command { executable } => {
                let mut cmd = Command::new(executable);
                cmd.env_clear().envs(system_env());
                let bytes = run(cmd).await?;
                for id in std::str::from_utf8(&bytes)?
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ensure!(
                        id.len() <= 1024 && ids.len() < 1024,
                        "Too many or too long event IDs"
                    );
                    ids.push(id.to_owned());
                }
                json!(true)
            }
            Self::Email { domain, maildir } => {
                let mut cmd = Command::new("python3");
                cmd.env_clear().envs(system_env()).args([
                    "-I",
                    "-S",
                    "-c",
                    include_str!("email.py"),
                    domain,
                ]);
                if let Some(path) = maildir {
                    cmd.arg(path);
                } else {
                    for key in ["HOST", "USER", "PASSWORD"] {
                        let value = std::env::var_os(format!("DCL_WATCH_IMAP_{key}"))
                            .context("Missing DCL_WATCH_IMAP_HOST, USER or PASSWORD")?;
                        cmd.env(key, value);
                    }
                    cmd.arg("");
                }
                cmd.arg(cursor.to_string());
                return Ok(serde_json::from_slice(&run(cmd).await?)?);
            }
            _ => cursor.clone(),
        };
        Ok((updated, ids))
    }
}

fn next(cron: &str) -> Result<Value> {
    let time = crate::task::cron::calc_next_run(cron, &Utc::now()).map_err(anyhow::Error::msg)?;
    Ok(json!(
        chrono::DateTime::parse_from_rfc3339(&time)?.timestamp()
    ))
}

fn fingerprint(path: &Path) -> Result<Value> {
    let metadata = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!("missing")),
        Err(e) => return Err(e.into()),
    };
    let mut items = vec![(path.to_owned(), metadata.len(), metadata.modified()?)];
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let m = entry.metadata()?;
            items.push((entry.path(), m.len(), m.modified()?));
        }
        items.sort_unstable();
    }
    let mut hash = Sha256::new();
    for item in items {
        hash.update(format!("{item:?}\n"));
    }
    Ok(json!(format!("{:x}", hash.finalize())))
}

fn system_env() -> impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)> {
    std::env::vars_os().filter(|(k, _)| k == "PATH" || k == "SystemRoot")
}

async fn run(mut cmd: Command) -> Result<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(45), async move {
        let mut child = cmd
            .hide_window()
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .unwrap()
            .take(262145)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(bytes.len() <= 262144, "Source output exceeds 256 KiB");
        ensure!(child.wait().await?.success(), "Source process failed");
        Ok(bytes)
    })
    .await
    .context("Source timed out")?
}
