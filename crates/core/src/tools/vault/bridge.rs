//! The OS sandbox starts a fresh `dcl brush`. Its otherwise unused stdin
//! carries a private socketpair, not a key, pathname, or listening service.
use anyhow::{ensure, Context, Result};
use deepseek_code_vault::{References, Zeroizing};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub(crate) const FLAG: &str = "--vault-stdin";
const LIMIT: usize = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
enum Request {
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
enum Reply {
    Text(String, i32),
    Inserted,
    Prepared(Vec<String>, Vec<(String, String)>),
}

impl Request {
    fn handle(self, refs: &References) -> Result<Reply> {
        match self {
            Self::Query(words) => {
                let (text, code) = deepseek_code_vault::command(refs.vault(), &words)?;
                Ok(Reply::Text(text, code))
            }
            Self::Insert(name, field, value) => {
                refs.vault()
                    .insert_field(&name, &field, value)
                    .map_err(|_| anyhow::anyhow!("Cannot insert Vault field"))?;
                Ok(Reply::Inserted)
            }
            Self::Prepare(program, mut args, mut env) => {
                refs.prepare(&program, &mut args, &mut env)?;
                Ok(Reply::Prepared(args, env))
            }
        }
    }
}

fn send(socket: &mut UnixStream, message: &impl Serialize) -> Result<()> {
    let bytes = Zeroizing::new(serde_json::to_vec(message)?);
    ensure!(bytes.len() <= LIMIT, "Vault message too large");
    socket.write_all(&(bytes.len() as u32).to_be_bytes())?;
    socket.write_all(&bytes)?;
    Ok(())
}

fn receive<T: DeserializeOwned>(socket: &mut UnixStream) -> Result<T> {
    let mut size = [0; 4];
    socket.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    ensure!(size <= LIMIT, "Vault message too large");
    let mut bytes = Zeroizing::new(vec![0; size]);
    socket.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("Invalid Vault message"))
}

pub(crate) fn channel() -> Result<File> {
    let active = super::ACTIVE.with(Clone::clone);
    let (mut parent, child) = UnixStream::pair()?;
    std::thread::Builder::new()
        .name("brush-vault".into())
        .spawn(move || {
            while let Ok(request) = receive::<Request>(&mut parent) {
                // Promotion to background, cancellation or tool exit revokes new requests.
                let Some(refs) = active.upgrade() else { break };
                let reply = request
                    .handle(&refs)
                    .map_err(|e| refs.redact(&e.to_string()));
                drop(refs);
                if send(&mut parent, &reply).is_err() {
                    break;
                }
            }
        })?;
    Ok(File::from(OwnedFd::from(child)))
}

#[derive(Clone)]
pub(crate) struct Client(Arc<Mutex<UnixStream>>);

impl Client {
    #[cfg(test)]
    pub(crate) fn for_test() -> Result<Self> {
        let socket = UnixStream::from(OwnedFd::from(channel()?));
        Ok(Self(Arc::new(Mutex::new(socket))))
    }

    pub(crate) fn from_stdin() -> Result<Self> {
        let socket = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
        socket
            .peer_addr()
            .context("Expected private Vault channel")?;
        let null = File::open("/dev/null")?;
        // SAFETY: only in the single-purpose Brush child before parsing any script.
        // The private duplicate is close-on-exec; commands must inherit null stdin.
        if unsafe { libc::dup2(null.as_raw_fd(), libc::STDIN_FILENO) } == -1 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self(Arc::new(Mutex::new(socket))))
    }

    fn call(&self, request: Request) -> Result<Reply> {
        let mut socket = self.0.lock().unwrap();
        send(&mut socket, &request)?;
        receive::<Result<Reply, String>>(&mut socket)
            .context("Vault foreground access ended")?
            .map_err(anyhow::Error::msg)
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

#[cfg(test)]
#[tokio::test]
async fn sandbox_lookups_end_with_the_foreground_call_but_masks_survive() -> Result<()> {
    use deepseek_code_vault::{Entry, Fields, Vault};

    let dir = tempfile::tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some("fixture passphrase"))?;
    let secret = "mock-channel-value";
    vault.save(
        &Entry {
            name: "demo".into(),
            fields: vec!["token".into()],
            ..Default::default()
        },
        &Fields::from([("token".into(), Zeroizing::new(secret.into()))]),
    )?;
    let request = || Request::Prepare("client".into(), vec!["vault://demo/token".into()], vec![]);
    let (client, filter) = super::scope(Some(vault), async {
        let client = Client::for_test()?;
        let words = ["get".into(), "demo".into(), "token".into()];
        assert_eq!(client.query(&words)?, ("vault://demo/token\n".into(), 0));
        assert!(matches!(client.call(request())?, Reply::Prepared(args, _) if args == [secret]));
        Ok::<_, anyhow::Error>((client, super::current().unwrap()))
    })
    .await?;
    assert!(client.call(request()).is_err());
    assert!(client
        .insert_field("new", "token", Zeroizing::new("fixture".into()))
        .is_err());
    assert_eq!(filter.redact(secret), "[REDACTED]");
    Ok(())
}
