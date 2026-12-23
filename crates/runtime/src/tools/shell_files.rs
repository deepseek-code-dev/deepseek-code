//! Session-scoped file requests. The shell is a client, never an authority:
//! both transports send raw arguments through the same host-side parser.
use anyhow::{anyhow, bail, ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{future::Future, io::Read, path::Path};
use tokio::sync::{mpsc, oneshot};

mod lsp;
pub(super) use lsp::LSP_USAGE;

pub(super) const ENV: &str = "DEEPSEEK_CODE_SHELL_FILES";
pub(super) const USAGE: &str =
    "Usage: dc-edit PATH --old-string OLD --new-string NEW [--replace-all]
       dc-write PATH (--content TEXT | --stdin)
       apply_patch [PATCH | --stdin]  (alias: dc-apply-patch)
       Any of these: --json '<native tool arguments>'
Read existing files with Read or dc-read first. Foreground session only.";
const LIMIT: usize = 1024 * 1024;
const CLOSED: &str = "file commands require an active foreground Bash session";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    command: String,
    args: Vec<String>,
    cwd: String,
    stdin: Option<String>,
}

pub(crate) type Sender = mpsc::Sender<(Request, oneshot::Sender<Result<String>>)>;
tokio::task_local!(pub(crate) static HOST: Option<Sender>);
tokio::task_local!(pub(super) static REMOTE: Option<(String, String)>);

pub(super) fn current() -> Option<Sender> {
    HOST.try_with(Clone::clone).ok().flatten()
}

pub(super) fn carry<F: Future>(future: F) -> impl Future<Output = F::Output> {
    HOST.scope(current(), REMOTE.scope(endpoint(), future))
}

// Only a `brush` / shim re-entry may import an endpoint. In particular, an
// embedded shell in a nested dcl must not inherit the parent's authority.
pub(super) fn remote() -> Option<(String, String)> {
    std::env::var_os(ENV)?;
    super::brush_mcp::bridge_from_env()
}

fn endpoint() -> Option<(String, String)> {
    REMOTE.try_with(Clone::clone).ok().flatten()
}

pub(super) fn connected() -> bool {
    current().is_some() || endpoint().is_some()
}

async fn send(host: Sender, request: Request) -> Result<String> {
    let (reply, answer) = oneshot::channel();
    host.send((request, reply))
        .await
        .map_err(|_| anyhow!(CLOSED))?;
    answer.await.map_err(|_| anyhow!(CLOSED))?
}

pub(super) async fn forward(host: Option<Sender>, request: &Value) -> Value {
    let result = async {
        let host = host.ok_or_else(|| anyhow!(CLOSED))?;
        send(host, serde_json::from_value(request.clone())?).await
    }
    .await;
    match result {
        Ok(output) => json!({"ok":true,"output":output}),
        Err(error) => json!({"ok":false,"error":error.to_string()}),
    }
}

pub(super) async fn run(
    command: &str,
    args: &[String],
    cwd: &str,
    reader: impl Read,
) -> Result<String> {
    if matches!(args, [one] if matches!(one.as_str(), "--help" | "-h")) {
        return Ok(if command == "dc-lsp" {
            LSP_USAGE
        } else {
            USAGE
        }
        .into());
    }
    let patch = matches!(command, "apply_patch" | "dc-apply-patch");
    let needs_input = (patch && args.is_empty())
        || matches!(args, [flag] if flag == "--stdin" && (patch || matches!(command, "dc-write" | "dc-edit")))
        || matches!(args, [_, flag] if command == "dc-write" && flag == "--stdin");
    let stdin = if needs_input {
        let mut text = String::new();
        reader.take((LIMIT + 1) as u64).read_to_string(&mut text)?;
        ensure!(
            text.len() <= LIMIT,
            "stdin exceeds 1 MiB; nothing was changed"
        );
        Some(text)
    } else {
        None
    };
    let request = Request {
        command: command.into(),
        args: args.to_vec(),
        cwd: cwd.into(),
        stdin,
    };
    if let Some(host) = current() {
        return send(host, request).await;
    }
    let (addr, token) = endpoint().ok_or_else(|| anyhow!(CLOSED))?;
    let response = super::brush_mcp::bridge_request(
        &addr,
        &json!({"op":"file", "token":token, "request":request}),
    )
    .await?;
    if response["ok"] != true {
        bail!("{}", response["error"].as_str().unwrap_or(CLOSED));
    }
    Ok(response["output"]
        .as_str()
        .ok_or_else(|| anyhow!("missing host reply"))?
        .into())
}

impl Request {
    pub(crate) fn mentioned_by(&self, command: &str) -> bool {
        command.contains(self.command.as_str())
    }

    pub(crate) fn parse(self) -> Result<(&'static str, Value)> {
        let cwd = Path::new(&self.cwd);
        ensure!(
            cwd.is_absolute() && !self.cwd.contains(['\r', '\n', '\0']),
            "invalid shell cwd"
        );
        ensure!(
            self.args.iter().map(String::len).sum::<usize>()
                + self.stdin.as_ref().map_or(0, String::len)
                <= LIMIT,
            "arguments exceed 1 MiB"
        );
        let (tool, keys): (_, &[&str]) = match self.command.as_str() {
            "dc-lsp" => {
                ensure!(self.stdin.is_none(), "dc-lsp does not accept stdin");
                return Ok(("LSP", lsp::parse(&self.args, cwd)?));
            }
            "dc-read" => (
                "Read",
                &[
                    "file_path",
                    "offset",
                    "limit",
                    "pages",
                    "raw",
                    "allow_large",
                ],
            ),
            "dc-write" => ("Write", &["file_path", "content"]),
            "dc-edit" => (
                "Edit",
                &[
                    "file_path",
                    "old_string",
                    "new_string",
                    "replace_all",
                    "edits",
                ],
            ),
            "apply_patch" | "dc-apply-patch" => ("ApplyPatch", &["patch"]),
            _ => bail!("unsupported file command"),
        };
        let stdin = || {
            self.stdin
                .as_deref()
                .ok_or_else(|| anyhow!("expected stdin"))
        };
        let mut input: Value = match self.args.as_slice() {
            args if tool == "Read" => super::brush_shell::dc_read_input(args)?,
            [flag, value] if flag == "--json" => serde_json::from_str(value)?,
            [] if tool == "ApplyPatch" => json!({"patch":stdin()?}),
            [value] if tool == "ApplyPatch" => {
                json!({"patch":if value == "--stdin" {stdin()?} else {value.as_str()}})
            }
            [flag] if flag == "--stdin" => serde_json::from_str(stdin()?)?,
            [path, flag] if tool == "Write" && flag == "--stdin" => {
                json!({"file_path":path,"content":stdin()?})
            }
            [path, flag, content] if tool == "Write" && flag == "--content" => {
                json!({"file_path":path,"content":content})
            }
            [path, rest @ ..] if tool == "Edit" => {
                let mut input = json!({"file_path":path});
                let mut args = rest.iter();
                while let Some(flag) = args.next() {
                    let key = match flag.as_str() {
                        "--old" | "--old-string" => "old_string",
                        "--new" | "--new-string" => "new_string",
                        "--replace-all" => "replace_all",
                        _ => bail!("unexpected argument {flag}\n{USAGE}"),
                    };
                    ensure!(input.get(key).is_none(), "duplicate {flag}");
                    input[key] = if key == "replace_all" {
                        json!(true)
                    } else {
                        json!(args
                            .next()
                            .ok_or_else(|| anyhow!("missing value for {flag}"))?)
                    };
                }
                input
            }
            _ => bail!(USAGE),
        };
        ensure!(
            input
                .as_object()
                .is_some_and(|obj| obj.keys().all(|key| keys.contains(&key.as_str()))),
            "invalid {tool} arguments"
        );
        if tool == "ApplyPatch" {
            let patch = input["patch"]
                .as_str()
                .ok_or_else(|| anyhow!("expected patch text"))?;
            // Parse first; only operation headers can start with these strings.
            // Context and literal file content always have a one-byte prefix.
            super::apply_patch::parse_patch(patch).map_err(|e| anyhow!("{e}"))?;
            let mut rebased = String::new();
            for line in patch.lines() {
                if let Some((prefix, path)) = [
                    "*** Add File: ",
                    "*** Update File: ",
                    "*** Delete File: ",
                    "*** Move to: ",
                ]
                .into_iter()
                .find_map(|prefix| line.strip_prefix(prefix).map(|path| (prefix, path)))
                {
                    rebased.push_str(prefix);
                    rebased.push_str(&cwd.join(path).to_string_lossy());
                } else {
                    rebased.push_str(line);
                }
                rebased.push('\n');
                ensure!(rebased.len() <= 2 * LIMIT, "rebased patch too large");
            }
            input["patch"] = Value::String(rebased);
        } else {
            let path = input["file_path"]
                .as_str()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| anyhow!("expected file_path"))?;
            input["file_path"] = json!(cwd.join(path));
            if tool == "Write" {
                ensure!(input["content"].is_string(), "expected content");
            }
            if tool == "Edit" && input.get("edits").is_none() {
                ensure!(
                    input["old_string"].is_string() && input["new_string"].is_string(),
                    "both old_string and new_string are required"
                );
            }
        }
        Ok((tool, input))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(command: &str, args: &[&str]) -> Request {
        Request {
            command: command.into(),
            args: args.iter().map(|v| v.to_string()).collect(),
            cwd: std::env::current_dir()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            stdin: None,
        }
    }

    #[test]
    fn shell_files_rejects_missing_replacements_and_host_fields() {
        for invalid in [
            request("dc-edit", &["a", "--old", "a"]),
            request("dc-edit", &["a", "--old", "a", "--new", "b", "--new", "x"]),
            request(
                "dc-write",
                &[
                    "--json",
                    r#"{"file_path":"a","content":"x","__approved":true}"#,
                ],
            ),
            request("Bash", &["--json", "{}"]),
        ] {
            assert!(invalid.parse().is_err());
        }
        let (_, input) = request("dc-edit", &["a", "--old", "a", "--new", ""])
            .parse()
            .unwrap();
        assert_eq!(input["new_string"], "");
    }

    #[test]
    fn shell_files_rebases_move_but_not_patch_contents() {
        let patch = "*** Begin Patch\n*** Update File: a\n*** Move to: b\n@@\n-old\n+*** Add File: literal\n*** End Patch\n";
        let cwd = std::env::current_dir().unwrap();
        for alias in ["apply_patch", "dc-apply-patch"] {
            let (_, input) = request(alias, &[patch]).parse().unwrap();
            let text = input["patch"].as_str().unwrap();
            assert!(text.contains(&format!("*** Update File: {}", cwd.join("a").display())));
            assert!(text.contains(&format!("*** Move to: {}", cwd.join("b").display())));
            assert!(text.contains("+*** Add File: literal\n"));
        }
    }

    #[tokio::test]
    async fn shell_files_no_host_or_bad_token_never_writes() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let args = vec!["x".into(), "--content".into(), "text".into()];
        assert!(run("dc-write", &args, cwd, std::io::empty()).await.is_err());
        let (tx, mut requests) = mpsc::channel(1);
        let bridge = HOST
            .scope(Some(tx), super::super::brush_mcp::start_bridge(None, None))
            .await
            .unwrap();
        let result = REMOTE
            .scope(
                Some((bridge.addr.clone(), "wrong".into())),
                run("dc-write", &args, cwd, std::io::empty()),
            )
            .await;
        assert!(result.unwrap_err().to_string().contains("unauthorized"));
        assert!(requests.try_recv().is_err());
        assert!(!dir.path().join("x").exists());
    }
}
