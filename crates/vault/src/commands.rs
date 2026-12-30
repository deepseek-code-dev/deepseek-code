use crate::{valid_name, References, State, Vault};
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};

/// Common, non-revealing query interface for the CLI and embedded Brush.
pub fn command(vault: &Vault, args: &[String]) -> Result<(String, i32)> {
    let json = args.iter().any(|arg| arg == "--json");
    let words: Vec<_> = args
        .iter()
        .map(String::as_str)
        .filter(|s| *s != "--json")
        .collect();
    ensure!(
        words
            .iter()
            .skip(1)
            .all(|s| valid_name(s) && !s.starts_with("--")),
        "Expected public Vault names only: letters, digits, `.`, `-` and `_`, no spaces. `dc-vault list --json` shows every entry and its fields"
    );
    let mut code = 0;
    let output = match words.as_slice() {
        ["status"] => {
            let state = match vault.state()? {
                State::New => "new",
                State::Locked => "locked",
                State::Unlocked => "unlocked",
            };
            if json {
                json!({"state":state}).to_string()
            } else {
                state.into()
            }
        }
        ["list"] | ["list", _] => {
            let mut entries = vault.list()?;
            if let Some(name) = words.get(1) {
                entries.retain(|e| e.name == *name);
                ensure!(!entries.is_empty(), "Vault entry not found");
            }
            if json {
                serde_json::to_string(&entries)?
            } else {
                entries
                    .iter()
                    .map(|e| {
                        format!(
                            "{}\t{}\t{}\t{}\t{}",
                            e.name,
                            e.fields.join(","),
                            if e.enabled { "enabled" } else { "disabled" },
                            e.expires_at.map_or("-".into(), |t| t.to_string()),
                            e.description
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        }
        ["get", name, _] | ["exists", name] | ["exists", name, _] => {
            let found = vault.list()?.iter().any(|e| {
                e.name == *name
                    && words
                        .get(2)
                        .is_none_or(|field| e.fields.iter().any(|f| f == field))
            });
            if words[0] == "get" {
                ensure!(found, "Vault entry or field not found");
                let reference = format!("vault://{name}/{}", words[2]);
                if json {
                    json!({"reference":reference}).to_string()
                } else {
                    reference
                }
            } else {
                code = i32::from(!found);
                if json {
                    json!({"exists":found}).to_string()
                } else {
                    found.to_string()
                }
            }
        }
        ["audit"] | ["audit", _] => {
            let mut events = vault.audit()?;
            if let Some(name) = words.get(1) {
                events.retain(|event| event.split_whitespace().nth(1) == Some(*name));
            }
            if json {
                serde_json::to_string(&events)?
            } else {
                events.join("\n")
            }
        }
        _ => bail!(
            "Expected status, list [NAME], get NAME FIELD, exists NAME [FIELD] or audit [NAME]"
        ),
    };
    Ok((format!("{output}\n"), code))
}

/// Literal KEY=value lines. This is not a shell script and is never sourced.
pub fn env_file(path: &Path) -> Result<Vec<(String, String)>> {
    const LIMIT: u64 = 1024 * 1024;
    let mut text = String::new();
    let file = std::fs::File::open(path)?;
    ensure!(file.metadata()?.is_file(), "Expected an environment file");
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    ensure!(
        text.len() <= LIMIT as usize && !text.contains('\0'),
        "Invalid or oversized environment file"
    );
    let mut result = Vec::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        let (key, value) = line.split_once('=').context("Expected NAME=value")?;
        ensure!(
            !key.is_empty()
                && key.bytes().enumerate().all(|(i, b)| b == b'_'
                    || b.is_ascii_alphabetic()
                    || (i > 0 && b.is_ascii_digit())),
            "Invalid environment variable name"
        );
        let value = match value.chars().next() {
            Some(quote @ ('\'' | '"')) => value[1..]
                .strip_suffix(quote)
                .context("Unclosed environment value")?,
            _ => value,
        };
        result.push((key.into(), value.into()));
    }
    Ok(result)
}

/// A real shell does not understand references. Launch the program directly,
/// without changing the environment of this process or re-parsing arguments.
pub fn run(vault: &Vault, file: Option<&Path>, command: &[String]) -> Result<i32> {
    let (program, args) = command
        .split_first()
        .context("Expected -- PROGRAM [ARGS...]")?;
    let mut args = args.to_vec();
    let mut env: Vec<_> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let v = v.into_string().ok()?;
            v.contains("vault://")
                .then(|| (k.to_string_lossy().into_owned(), v))
        })
        .collect();
    if let Some(path) = file {
        for (key, value) in env_file(path)? {
            env.retain(|(k, _)| k != &key);
            env.push((key, value));
        }
    }
    let refs = References::new(vault.clone());
    refs.prepare(Path::new(program), &mut args, &mut env)?;
    let mut child = Command::new(program)
        .args(args)
        .envs(env)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Vault could not start program")?;
    let mut stdout = refs.filter(child.stdout.take().unwrap());
    let mut stderr = refs.filter(child.stderr.take().unwrap());
    let errors = std::thread::spawn(move || io::copy(&mut stderr, &mut io::stderr()));
    let output = io::copy(&mut stdout, &mut io::stdout());
    drop(stdout);
    let status = child.wait()?;
    errors
        .join()
        .map_err(|_| anyhow::anyhow!("Failed to read stderr"))??;
    output?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests;
