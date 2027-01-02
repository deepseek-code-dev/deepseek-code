//! The local control channel to the phone lines of a running `dcl im run`.
//! Commands are never put on disk for a restarted process to replay, and no
//! PBX credentials travel over it.
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};

#[derive(Serialize, Deserialize)]
pub enum Command {
    Status,
    Call {
        from: String,
        to: String,
        about: String,
    },
    /// A call that belongs to the connection: closing it hangs up.
    Place(Order),
    Hangup,
}

/// One call that the AI makes for the user.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    /// The calling line; the only one that may call out if absent.
    pub from: Option<String>,
    pub to: String,
    /// Said right after the AI has introduced itself.
    pub opening: String,
    /// What to find out and the facts to use. Never read out as it is.
    pub brief: String,
    /// `en` or `zh`; the line's own language if absent.
    pub language: Option<String>,
}

impl Order {
    pub fn validate(&self) -> Result<()> {
        number(&self.to)?;
        if let Some(from) = &self.from {
            number(from)?;
        }
        ensure!(
            !self.opening.trim().is_empty()
                && self.opening.len() <= 512
                && !self.opening.chars().any(char::is_control),
            "opening must be one spoken sentence of at most 512 bytes"
        );
        ensure!(
            !self.brief.trim().is_empty() && self.brief.len() <= 8192,
            "brief must have 1 to 8192 bytes"
        );
        ensure!(
            matches!(self.language.as_deref(), None | Some("en" | "zh")),
            "language must be en or zh"
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub enum Placed {
    Started { session: String, directory: PathBuf },
    Refused(String),
}

#[derive(Serialize, Deserialize)]
pub struct Address {
    pub port: u16,
    pub token: String,
}

impl Address {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join("phone-control.json")
    }
}

pub fn number(s: &str) -> Result<()> {
    let digits = s.strip_prefix('+').unwrap_or(s);
    ensure!(
        (1..=15).contains(&digits.len()) && digits.bytes().all(|c| c.is_ascii_digit()),
        "expected one phone number (digits with optional leading +)"
    );
    Ok(())
}

async fn connect(dir: &Path, command: Command) -> Result<TcpStream> {
    let addr = std::fs::read(Address::path(dir)).context("start dcl im run first")?;
    let addr: Address = serde_json::from_slice(&addr)?;
    let mut s = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, addr.port))
        .await
        .context("start dcl im run first")?;
    let mut line = serde_json::to_vec(&(addr.token, command))?;
    line.push(b'\n');
    s.write_all(&line).await?;
    Ok(s)
}

pub async fn request(dir: &Path, command: Command) -> Result<String> {
    timeout(Duration::from_secs(12), async {
        let s = connect(dir, command).await?;
        let mut result = String::new();
        s.take(65536).read_to_string(&mut result).await?;
        ensure!(
            !result.is_empty(),
            "phone command not acknowledged; check sessions before retrying"
        );
        Ok(result)
    })
    .await
    .context("phone command timeout; check sessions before retrying")?
}

/// A call in progress. Dropping it hangs up.
pub struct PlacedCall {
    pub session: String,
    /// Holds `transcript.jsonl` and the recorded tracks.
    pub directory: PathBuf,
    _connection: BufReader<TcpStream>,
}

pub async fn place(dir: &Path, order: Order) -> Result<PlacedCall> {
    order.validate()?;
    timeout(Duration::from_secs(12), async {
        let mut s = BufReader::new(connect(dir, Command::Place(order)).await?);
        let mut line = String::new();
        (&mut s).take(65536).read_line(&mut line).await?;
        ensure!(
            !line.is_empty(),
            "the phone service did not confirm the call; check before calling again"
        );
        match serde_json::from_str(&line)? {
            Placed::Started { session, directory } => Ok(PlacedCall {
                session,
                directory,
                _connection: s,
            }),
            Placed::Refused(reason) => bail!("{reason}"),
        }
    })
    .await
    .context("the phone service did not answer; check before calling again")?
}
