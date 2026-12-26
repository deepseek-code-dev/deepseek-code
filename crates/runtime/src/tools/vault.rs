//! An authorized foreground tool owns the capability. A Brush thread can
//! outlive it after promotion; keep its output filter but revoke new lookups.
use anyhow::{ensure, Context, Result};
use deepseek_code_vault::{References, Vault, Zeroizing};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

#[cfg(unix)]
pub(super) mod bridge;

#[derive(Serialize, Deserialize)]
pub(super) enum Request {
    Query(Vec<String>),
    Insert(String, String, #[serde(with = "secret")] Zeroizing<String>),
    Prepare(PathBuf, Vec<String>, Vec<(String, String)>),
}

mod secret {
    use super::*;

    pub(super) fn serialize<S: serde::Serializer>(
        value: &str,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(value)
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<Zeroizing<String>, D::Error> {
        String::deserialize(d).map(Zeroizing::new)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) enum Reply {
    Text(String, i32),
    Inserted,
    Prepared(Vec<String>, Vec<(String, String)>),
}

impl Request {
    pub(super) fn handle(self, refs: &References) -> Result<Reply> {
        match self {
            Self::Query(words) => {
                let (text, code) = deepseek_code_vault::command(refs.vault(), &words)?;
                Ok(Reply::Text(text, code))
            }
            Self::Insert(name, field, value) => {
                refs.vault()
                    .insert_field(&name, &field, value)
                    .map_err(|error| {
                        // Only fixed text leaves the Vault.
                        let taken = error.to_string() == deepseek_code_vault::FIELD_TAKEN;
                        anyhow::anyhow!(if taken {
                            deepseek_code_vault::FIELD_TAKEN
                        } else {
                            "Cannot insert Vault field"
                        })
                    })?;
                Ok(Reply::Inserted)
            }
            Self::Prepare(program, mut args, mut env) => {
                refs.prepare(&program, &mut args, &mut env)?;
                Ok(Reply::Prepared(args, env))
            }
        }
    }
}

tokio::task_local! {
    static ACTIVE: Weak<References>;
}

pub(crate) async fn scope<F: Future>(vault: Option<Vault>, future: F) -> F::Output {
    let owner = vault.map(|v| Arc::new(References::new(v)));
    let active = owner.as_ref().map(Arc::downgrade).unwrap_or_default();
    ACTIVE.scope(active, future).await
}

pub(super) fn carry<F: Future>(future: F) -> impl Future<Output = F::Output> {
    ACTIVE.scope(ACTIVE.try_with(Clone::clone).unwrap_or_default(), future)
}

/// Keep status executable even when the Vault is locked. Only a failed direct
/// Brush query without a capability needs recovery; never classify stderr.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct StatusWithoutAccess(pub String);

pub(crate) fn is_unscoped_status(command: &str) -> bool {
    let command = command.trim_matches([' ', '\t', '\n']);
    let mut words = command.split([' ', '\t']).filter(|s| !s.is_empty());
    words.next() == Some("dc-vault")
        && !command.contains('\n')
        && words.filter(|s| *s != "--json").eq(["status"])
        && current().is_none()
}

pub(super) fn current() -> Option<References> {
    ACTIVE
        .try_with(Weak::upgrade)
        .ok()
        .flatten()
        .as_deref()
        .cloned()
}

/// The foreground call's Vault access, for commands a system shell runs. It ends
/// with the call, as everything else that holds [`ACTIVE`] does.
#[derive(Clone)]
pub(crate) struct ShellAccess {
    active: Weak<References>,
    command: Arc<str>,
}

impl ShellAccess {
    /// Returns the access of the current call, if it has any.
    pub(super) fn for_command(command: &str) -> Option<Self> {
        let active = ACTIVE.try_with(Clone::clone).ok()?;
        active.upgrade()?;
        Some(Self {
            active,
            command: command.into(),
        })
    }

    /// Answers a [`Client`]. Other programs the shell starts could ask too, so values
    /// are only given out for entries that the command itself names.
    pub(super) fn answer(&self, request: Value) -> Result<Value, String> {
        let refs = self.active.upgrade().ok_or("Vault foreground access ended")?;
        let request: Request =
            serde_json::from_value(request).map_err(|_| "Invalid Vault message")?;
        if let Request::Prepare(_, args, env) = &request {
            let texts = args.iter().chain(env.iter().map(|(_, value)| value));
            if !texts.flat_map(|text| named_fields(text)).all(|(name, field)| {
                self.command.contains("--env-file")
                    || (self.command.contains(name) && self.command.contains(field))
            }) {
                return Err("The command does not name this Vault entry and field".into());
            }
        }
        let reply = request
            .handle(&refs)
            .map_err(|err| refs.redact(&err.to_string()))?;
        serde_json::to_value(reply).map_err(|_| "Invalid Vault reply".into())
    }
}

fn named_fields(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.split("vault://").skip(1).map(|rest| {
        let end = |s: &str| {
            s.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
                .unwrap_or(s.len())
        };
        let (name, rest) = rest.split_at(end(rest));
        let field = rest.strip_prefix('/').unwrap_or_default();
        (name, &field[..end(field)])
    })
}

/// A shell process's access to its host's Vault.
#[derive(Clone)]
pub(crate) enum Client {
    /// The private channel of a sandboxed Brush.
    #[cfg(unix)]
    Channel(bridge::Client),
    /// The host's bridge for commands in a system shell.
    Host { addr: String, token: String },
}

impl Client {
    fn call(&self, request: Request) -> Result<Reply> {
        match self {
            #[cfg(unix)]
            Self::Channel(channel) => channel.call(request),
            Self::Host { addr, token } => {
                use std::io::{BufRead, Write};
                let message = serde_json::json!({"token": token, "op": "vault", "request": request});
                let mut bytes = Zeroizing::new(serde_json::to_vec(&message)?);
                bytes.push(b'\n');
                let mut socket = std::net::TcpStream::connect(addr).context("No Vault access")?;
                socket.write_all(&bytes)?;
                let mut line = Zeroizing::new(String::new());
                std::io::BufReader::new(socket).read_line(&mut line)?;
                let mut reply: Value =
                    serde_json::from_str(&line).context("Vault foreground access ended")?;
                ensure!(
                    reply["ok"] == true,
                    "{}",
                    reply["error"].as_str().unwrap_or("No Vault access")
                );
                serde_json::from_value(reply["reply"].take()).context("Invalid Vault reply")
            }
        }
    }

    pub(crate) fn query(&self, words: &[String]) -> Result<(String, i32)> {
        let Reply::Text(text, code) = self.call(Request::Query(words.to_vec()))? else {
            anyhow::bail!("Invalid Vault reply")
        };
        Ok((text, code))
    }

    pub(crate) fn insert_field(
        &self,
        name: &str,
        field: &str,
        value: Zeroizing<String>,
    ) -> Result<()> {
        let Reply::Inserted = self.call(Request::Insert(name.into(), field.into(), value))? else {
            anyhow::bail!("Invalid Vault reply")
        };
        Ok(())
    }

    pub(crate) fn prepare(&self, request: &mut brush_core::processes::LaunchRequest) -> Result<()> {
        let mut env = Vec::new();
        request.env.retain(|(key, value)| {
            if value.contains("vault://") {
                env.push((key.clone(), value.clone()));
                false
            } else {
                true
            }
        });
        let Reply::Prepared(args, env) = self.call(Request::Prepare(
            request.program.clone(),
            std::mem::take(&mut request.args),
            env,
        ))?
        else {
            anyhow::bail!("Invalid Vault reply")
        };
        request.args = args;
        request.env.extend(env);
        Ok(())
    }
}
