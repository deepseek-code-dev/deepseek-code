//! `dc-todo-read` and `dc-todo-write`: the session todo list (`TodoRead` /
//! `TodoWrite`) as `brush` builtins, so a script can update progress in the
//! same Bash call that does the work.
//!
//! The session is trusted context set by the engine, never taken from the
//! script: in-process runs read it from task-local storage and a sandboxed
//! `dcl brush` child reads it from the environment its parent set.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub const READ_COMMAND: &str = "dc-todo-read";
pub const WRITE_COMMAND: &str = "dc-todo-write";
pub(crate) const COMMANDS: [&str; 2] = [READ_COMMAND, WRITE_COMMAND];

/// Environment carrying the session into a `dcl brush` subprocess.
pub const ROOT_ENV: &str = "DEEPSEEK_CODE_BRUSH_TODO_ROOT";
pub const SESSION_ENV: &str = "DEEPSEEK_CODE_BRUSH_TODO_SESSION";
pub(super) const RECEIPT_ENV: &str = "DEEPSEEK_CODE_BRUSH_TODO_RECEIPT";

pub(crate) const READ_USAGE: &str = "Usage: dc-todo-read [--json]\n\nPrint the session todo list: `[ ]` pending, `[>]` in progress, `[x]` completed.\n--json prints {\"todos\":[...]} as TodoRead returns it.";
pub(crate) const WRITE_USAGE: &str = "Usage: dc-todo-write [--pending <text>] [--in-progress <text>] [--completed <text>] ...\n       dc-todo-write --json '<todos>' | --stdin | --clear\n\nReplace the whole session todo list, like TodoWrite. Items keep the order of\ntheir flags; at most one should be in progress. Completing every item clears\nthe list. --json and --stdin take {\"todos\":[...]} or a bare array of\n{\"content\",\"status\",\"activeForm\"?} objects. Prints the saved list.";

/// The session whose todo list the builtins use.
#[derive(Clone, Debug)]
pub(crate) struct BrushTodoContext {
    pub root: PathBuf,
    pub session: String,
    // Shared with this call's brush thread, not with other calls in the session.
    last_write: Arc<Mutex<Option<Value>>>,
    receipt: Option<PathBuf>,
    /// The host's address and token. A sandboxed child cannot write the store.
    host: Option<(String, String)>,
}

impl BrushTodoContext {
    pub(crate) fn new(root: PathBuf, session: String) -> Self {
        Self {
            root,
            session,
            last_write: Default::default(),
            receipt: None,
            host: None,
        }
    }

    fn execute(&self, tool: &str, input: Value) -> Result<Value> {
        let own = |input| super::tasks::execute_for_session(tool, input, &self.root, &self.session);
        let Some((addr, token)) = &self.host else {
            return own(input);
        };
        // A sandbox with its own network does not reach the host.
        let Ok(stream) = std::net::TcpStream::connect(addr) else {
            return own(input).context("this sandbox cannot use the list; call TodoWrite instead");
        };
        let request = json!({"op": "todo", "token": token, "tool": tool, "input": input});
        let mut reply = super::brush_mcp::bridge_request_blocking(stream, &request)?;
        if reply["ok"] != true {
            bail!("{}", reply["error"].as_str().unwrap_or("the session did not answer"));
        }
        Ok(reply["value"].take())
    }

    /// The host's side of `execute` in a child.
    pub(super) fn answer(&self, request: &Value) -> Value {
        let tool = match request["tool"].as_str() {
            Some(tool @ ("TodoRead" | "TodoWrite")) => tool,
            _ => return json!({"ok": false, "error": "unknown todo command"}),
        };
        let mut last_write = self.last_write.lock().unwrap_or_else(|e| e.into_inner());
        match self.execute(tool, request["input"].clone()) {
            Ok(value) => {
                if tool == "TodoWrite" {
                    *last_write = Some(value["todos"].clone());
                }
                json!({"ok": true, "value": value})
            }
            Err(error) => json!({"ok": false, "error": format!("{error:#}")}),
        }
    }

    // A sandboxed child cannot share last_write. Keep the original file handle
    // so the parent reads only this invocation's writes, not a later session state.
    pub(super) fn child_receipt(&self) -> Option<tempfile::NamedTempFile> {
        tempfile::Builder::new()
            .prefix(".brush-todos-")
            .tempfile_in(self.root.join("state/shell-cwd"))
            .ok()
    }
}

/// Only a committed write produces a snapshot. An empty array clears the UI.
pub(super) fn take_snapshot() -> Option<Value> {
    TODO_CONTEXT
        .try_with(|ctx| ctx.as_ref()?.last_write.lock().ok()?.take())
        .ok()?
}

tokio::task_local! {
    static TODO_CONTEXT: Option<BrushTodoContext>;
}

/// Runs `future` with `ctx` visible to in-process `brush` executions.
pub(crate) async fn scope<F: Future>(ctx: Option<BrushTodoContext>, future: F) -> F::Output {
    TODO_CONTEXT.scope(ctx, future).await
}

/// The active context: the task-local one, or the one a parent process passed.
pub(crate) fn current() -> Option<BrushTodoContext> {
    TODO_CONTEXT
        .try_with(Clone::clone)
        .ok()
        .flatten()
        .or_else(from_env)
}

/// Only the context set for this task, ignoring the environment.
pub(crate) fn task_context() -> Option<BrushTodoContext> {
    TODO_CONTEXT.try_with(Clone::clone).ok().flatten()
}

fn from_env() -> Option<BrushTodoContext> {
    let root = std::env::var_os(ROOT_ENV).filter(|value| !value.is_empty())?;
    let session = std::env::var(SESSION_ENV).ok().filter(|value| !value.is_empty())?;
    let mut ctx = BrushTodoContext::new(PathBuf::from(root), session);
    ctx.receipt = std::env::var_os(RECEIPT_ENV).map(PathBuf::from);
    ctx.host = super::brush_mcp::bridge_from_env();
    Some(ctx)
}

/// Runs one of the builtins; `stdin` is read only for `--stdin`.
pub(crate) fn run(
    command: &str,
    args: &[String],
    stdin: impl FnOnce() -> Result<String>,
) -> (String, String, i32) {
    if args.iter().any(|arg| matches!(arg.as_str(), "-h" | "--help")) {
        let usage = if command == READ_COMMAND { READ_USAGE } else { WRITE_USAGE };
        return (format!("{usage}\n"), String::new(), 0);
    }
    let outcome = current()
        .ok_or_else(|| anyhow!("no session todo list is available in this shell"))
        .and_then(|ctx| match command {
            READ_COMMAND => read(&ctx, args),
            WRITE_COMMAND => write(&ctx, args, stdin),
            _ => Err(anyhow!("unknown todo command")),
        });
    match outcome {
        Ok(stdout) => (stdout, String::new(), 0),
        Err(error) => (String::new(), format!("{command}: {error:#}\n"), 1),
    }
}

fn read(ctx: &BrushTodoContext, args: &[String]) -> Result<String> {
    let mut json_output = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json_output = true,
            other => bail!("unknown argument: {other}\n{READ_USAGE}"),
        }
    }
    let value = ctx.execute("TodoRead", json!({}))?;
    Ok(if json_output {
        format!("{value}\n")
    } else {
        render(&value)
    })
}

fn write(
    ctx: &BrushTodoContext,
    args: &[String],
    stdin: impl FnOnce() -> Result<String>,
) -> Result<String> {
    let todos = parse_write_args(args, stdin)?;
    let mut last_write = ctx.last_write.lock().unwrap_or_else(|e| e.into_inner());
    let value = ctx.execute("TodoWrite", json!({ "todos": todos }))?;
    if let Some(path) = &ctx.receipt {
        // Do not recreate the file if the parent stopped waiting for this child.
        if let Ok(file) = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)
        {
            let _ = serde_json::to_writer(std::io::BufWriter::new(file), &value["todos"]);
        }
    } else {
        *last_write = Some(value["todos"].clone());
    }
    Ok(render(&value))
}

fn parse_write_args(args: &[String], stdin: impl FnOnce() -> Result<String>) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut payload: Option<String> = None;
    let mut clear = false;
    let mut stdin = Some(stdin);
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (arg, None),
        };
        let mut value = || -> Result<String> {
            if let Some(value) = inline.clone() {
                return Ok(value);
            }
            i += 1;
            args.get(i).cloned().ok_or_else(|| anyhow!("missing value for {flag}"))
        };
        match flag {
            "--pending" => items.push(json!({"content": value()?, "status": "pending"})),
            "--in-progress" | "--in_progress" => {
                items.push(json!({"content": value()?, "status": "in_progress"}))
            }
            "--completed" | "--done" => items.push(json!({"content": value()?, "status": "completed"})),
            "--json" => {
                let raw = value()?;
                payload = Some(if raw == "-" {
                    let read_stdin = stdin.take().ok_or_else(|| anyhow!("stdin was already read"))?;
                    read_stdin()?
                } else {
                    raw
                });
            }
            "--stdin" | "-" => {
                let read_stdin = stdin.take().ok_or_else(|| anyhow!("stdin was already read"))?;
                payload = Some(read_stdin()?);
            }
            "--clear" => clear = true,
            other => bail!("unknown argument: {other}\n{WRITE_USAGE}"),
        }
        i += 1;
    }
    let sources = usize::from(!items.is_empty()) + usize::from(payload.is_some()) + usize::from(clear);
    if sources == 0 {
        bail!("no todos given; pass status flags, --json, --stdin or --clear\n{WRITE_USAGE}");
    }
    if sources > 1 {
        bail!("use only one of status flags, --json/--stdin and --clear");
    }
    if clear {
        return Ok(Vec::new());
    }
    if let Some(raw) = payload {
        let parsed: Value = serde_json::from_str(raw.trim()).context("invalid todo JSON")?;
        return match parsed {
            Value::Array(items) => Ok(items),
            Value::Object(mut object) => match object.remove("todos") {
                Some(Value::Array(items)) => Ok(items),
                _ => bail!("todo JSON must be an array or an object with a \"todos\" array"),
            },
            _ => bail!("todo JSON must be an array or an object with a \"todos\" array"),
        };
    }
    Ok(items)
}

fn render(value: &Value) -> String {
    let todos = value["todos"].as_array().map(Vec::as_slice).unwrap_or_default();
    if todos.is_empty() {
        return "No todos.\n".to_owned();
    }
    let mut out = String::new();
    for todo in todos {
        let mark = match todo["status"].as_str() {
            Some("completed") => "[x]",
            Some("in_progress") => "[>]",
            _ => "[ ]",
        };
        let content = todo["content"].as_str().unwrap_or_default();
        out.push_str(&format!("{mark} {content}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> (tempfile::TempDir, BrushTodoContext) {
        let root = tempfile::tempdir().unwrap();
        let ctx =
            BrushTodoContext::new(root.path().to_path_buf(), uuid::Uuid::new_v4().to_string());
        (root, ctx)
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn no_stdin() -> Result<String> {
        panic!("stdin must not be read")
    }

    #[tokio::test]
    async fn foreground_bash_records_only_the_last_committed_todo_write() {
        let (root, ctx) = context();
        let cwd = root.path().to_str().unwrap();
        scope(Some(ctx), async {
            let bash = |command: &str| {
                super::super::tool_bash_async(json!({"command":command, "shell":"brush"}), cwd)
            };
            let result = bash("dc-todo-write --pending first; dc-todo-write --in-progress next > /dev/null; false")
                .await.unwrap();
            assert_eq!(result["success"], false);
            assert_eq!(result["todo_snapshot"], json!([{"content":"next", "status":"in_progress"}]));
            let result = bash("dc-todo-write --bogus; dc-todo-read").await.unwrap();
            assert!(result.get("todo_snapshot").is_none());
            let result = bash("true && dc-todo-write --completed next").await.unwrap();
            assert_eq!(result["todo_snapshot"], json!([]));
        })
        .await;
    }

    #[test]
    fn child_receipt_records_only_its_own_committed_writes() {
        let (_root, mut child) = context();
        std::fs::create_dir_all(child.root.join("state/shell-cwd")).unwrap();
        let receipt = child.child_receipt().unwrap();
        child.receipt = Some(receipt.path().into());
        assert!(write(&child, &args(&["--unknown"]), no_stdin).is_err());
        assert_eq!(receipt.as_file().metadata().unwrap().len(), 0);
        write(&child, &args(&["--pending", "first"]), no_stdin).unwrap();
        write(&child, &args(&["--completed", "first"]), no_stdin).unwrap();
        let other = BrushTodoContext::new(child.root.clone(), child.session.clone());
        write(&other, &args(&["--pending", "later"]), no_stdin).unwrap();
        assert_eq!(
            serde_json::from_reader::<_, Value>(receipt).unwrap(),
            json!([])
        );
    }

    #[tokio::test]
    async fn a_child_that_cannot_write_the_store_asks_its_host() {
        let (_root, host) = context();
        let bridge = scope(
            Some(host.clone()),
            super::super::brush_mcp::start_bridge(None, None),
        )
        .await
        .unwrap();
        // The child sees no usable data directory of its own.
        let child = |token: &str| {
            let mut child = BrushTodoContext::new("/dev/null/none".into(), host.session.clone());
            child.host = Some((bridge.addr.clone(), token.to_owned()));
            child
        };
        let ask = |ctx: BrushTodoContext, command: &'static str, flags: &'static [&'static str]| {
            tokio::task::spawn_blocking(move || match command {
                READ_COMMAND => read(&ctx, &args(flags)),
                _ => write(&ctx, &args(flags), no_stdin),
            })
        };
        let out = ask(child(&bridge.token), WRITE_COMMAND, &["--in-progress", "send"]).await.unwrap();
        assert_eq!(out.unwrap(), "[>] send\n");
        assert_eq!(scope(Some(host.clone()), async { take_snapshot() }).await,
            Some(json!([{"content": "send", "status": "in_progress"}])));
        let out = ask(child(&bridge.token), READ_COMMAND, &[]).await.unwrap();
        assert_eq!(out.unwrap(), "[>] send\n");
        assert!(scope(Some(host.clone()), async { take_snapshot() }).await.is_none());
        let mut cut_off = child(&bridge.token);
        cut_off.host = Some(("127.0.0.1:1".into(), bridge.token.clone()));
        let failed = ask(cut_off, WRITE_COMMAND, &["--clear"]).await.unwrap();
        assert!(failed.unwrap_err().to_string().contains("call TodoWrite instead"));
        let refused = ask(child("other"), WRITE_COMMAND, &["--clear"]).await.unwrap();
        assert!(refused.unwrap_err().to_string().contains("unauthorized"));
        assert_eq!(read(&host, &[]).unwrap(), "[>] send\n");
    }

    #[tokio::test]
    async fn status_flags_replace_the_list_and_read_renders_it() {
        let (_root, ctx) = context();
        let (out, err, code) = scope(Some(ctx.clone()), async {
            run(
                WRITE_COMMAND,
                &args(&["--completed", "plan", "--in-progress=build", "--pending", "test"]),
                no_stdin,
            )
        })
        .await;
        assert_eq!((err.as_str(), code), ("", 0));
        assert_eq!(out, "[x] plan\n[>] build\n[ ] test\n");
        let saved = crate::tools::tasks::execute_for_session("TodoRead", json!({}), &ctx.root, &ctx.session).unwrap();
        assert_eq!(saved["todos"][1], json!({"content": "build", "status": "in_progress"}));

        let (out, _, code) = scope(Some(ctx.clone()), async { run(READ_COMMAND, &[], no_stdin) }).await;
        assert_eq!((out.as_str(), code), ("[x] plan\n[>] build\n[ ] test\n", 0));
        let (out, _, _) = scope(Some(ctx), async { run(READ_COMMAND, &args(&["--json"]), no_stdin) }).await;
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), saved);
    }

    #[tokio::test]
    async fn json_stdin_and_clear_write_the_list() {
        let (_root, ctx) = context();
        let json_arg = r#"{"todos":[{"content":"a","status":"pending","activeForm":"Doing a"}]}"#;
        let (out, _, code) =
            scope(Some(ctx.clone()), async { run(WRITE_COMMAND, &args(&["--json", json_arg]), no_stdin) }).await;
        assert_eq!((out.as_str(), code), ("[ ] a\n", 0));
        let (out, _, code) = scope(Some(ctx.clone()), async {
            run(WRITE_COMMAND, &args(&["--stdin"]), || {
                Ok(r#"[{"content":"b","status":"in_progress"}]"#.to_owned())
            })
        })
        .await;
        assert_eq!((out.as_str(), code), ("[>] b\n", 0));
        let (out, _, code) =
            scope(Some(ctx.clone()), async { run(WRITE_COMMAND, &args(&["--clear"]), no_stdin) }).await;
        assert_eq!((out.as_str(), code), ("No todos.\n", 0));
        let (out, _, _) = scope(Some(ctx), async {
            run(WRITE_COMMAND, &args(&["--completed", "only"]), no_stdin)
        })
        .await;
        assert_eq!(out, "No todos.\n", "completing every item clears the list");
    }

    #[tokio::test]
    async fn invalid_input_fails_without_replacing_the_list() {
        let (_root, ctx) = context();
        scope(Some(ctx.clone()), async { run(WRITE_COMMAND, &args(&["--pending", "keep"]), no_stdin) }).await;
        for bad in [
            args(&[]),
            args(&["--pending"]),
            args(&["--bogus", "x"]),
            args(&["--pending", "a", "--clear"]),
            args(&["--json", "{\"todos\":[{\"content\":\"x\",\"status\":\"made_up\"}]}"]),
            args(&["--json", "not json"]),
        ] {
            let (out, err, code) =
                scope(Some(ctx.clone()), async { run(WRITE_COMMAND, &bad, no_stdin) }).await;
            assert_eq!(code, 1, "{bad:?}");
            assert!(out.is_empty() && err.starts_with("dc-todo-write: "), "{bad:?}: {err}");
        }
        let (out, _, _) = scope(Some(ctx), async { run(READ_COMMAND, &[], no_stdin) }).await;
        assert_eq!(out, "[ ] keep\n");
    }

    #[tokio::test]
    async fn help_works_and_a_missing_session_is_an_error() {
        let (out, _, code) = run(WRITE_COMMAND, &args(&["--help"]), no_stdin);
        assert!(out.starts_with("Usage: dc-todo-write") && code == 0);
        let (_, err, code) = scope(None, async { run(READ_COMMAND, &[], no_stdin) }).await;
        assert_eq!(code, 1);
        assert!(err.contains("no session todo list"), "{err}");
    }
}
