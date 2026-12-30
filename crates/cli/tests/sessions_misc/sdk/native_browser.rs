//! The real `dcl` with the native Browser backend, driven by a local
//! scripted model. Chrome is real (no mock of the browser); dsb, Node, Java
//! and Python are replaced by recording stubs that fail, and `DSB_BASE_URL`
//! points at a counting sentinel, so any use of the old chain shows up.
//!
//! Needs a non-root user, a display (Xvfb counts) and Chrome
//! (`DEEPSEEK_CODE_BROWSER_CHROME` or PATH). Run explicitly:
//! `cargo test -p deepseek-code-cli --test sessions_misc -- sdk::live_native_browser_without_dsb --ignored --exact`

use super::*;
use std::io::{BufRead as _, Read as _, Write as _};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A page that counts form submissions on the server.
fn site() -> (String, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                    break;
                }
                if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let page = if line.starts_with("POST") {
                seen.fetch_add(1, Ordering::SeqCst);
                format!("已收到：{}", String::from_utf8_lossy(&body))
            } else {
                "<!doctype html><meta charset=utf-8><title>dcl native</title><textarea id=name></textarea>\
                 <button id=go onclick=\"fetch('/s',{method:'POST',body:document.getElementById('name').value}).then(r=>r.text()).then(t=>{const p=document.createElement('p');p.id='receipt';p.textContent=t;document.body.append(p)})\">提交</button>"
                    .into()
            };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
        }
    });
    (base, count)
}

/// Counts every request that reaches the dsb address.
async fn sentinel() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let app = Router::new().fallback(move || {
        seen.fetch_add(1, Ordering::SeqCst);
        async { Json(json!({"ok":false})) }
    });
    (
        url,
        hits,
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
    )
}

/// `dsb`, `node`, `java`, `python`, `python3` that record their use and fail.
fn stubs(dir: &Path) -> std::path::PathBuf {
    let bin = dir.join("stub-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.join("stub-calls.log");
    for name in ["dsb", "node", "java", "python", "python3", "npx"] {
        let path = bin.join(name);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\necho \"{name} $*\" >> '{}'\nexit 97\n",
                log.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    bin
}

fn launch(root: &Path, extra: &[&str], dsb: &str, stub_bin: &Path) -> Client {
    let mut command = fixture_cli();
    command.args([
        "--data-dir",
        root.join("data").to_str().unwrap(),
        "--path",
        root.to_str().unwrap(),
        "--output-format",
        "stream-json",
        "--permission-mode",
        "accept-edits",
        "--print",
        "--input-format",
        "stream-json",
    ]);
    command.args(extra);
    let path = format!(
        "{}:{}",
        stub_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    command
        .env("CLAUDE_SDK_FIXTURE_KEY", "fixture-only")
        // The host's backend choice reaches the process that runs the tool.
        .env("DEEPSEEK_CODE_BROWSER_BACKEND", "native")
        .env("DSB_BASE_URL", dsb)
        .env("PATH", path)
        .env_remove("DSB_TASK_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    for key in [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "API_BASE_URL",
        "ANTHROPIC_BASE_URL",
        "OPENAI_BASE_URL",
        "CLAUDE_MODEL",
        "RUST_LOG",
    ] {
        command.env_remove(key);
    }
    let mut child = command.spawn().unwrap();
    let input = child.stdin.take();
    let output = BufReader::new(child.stdout.take().unwrap()).lines();
    Client {
        child,
        input,
        output,
        stderr: None,
    }
}

fn outputs(requests: &[Value]) -> Vec<String> {
    requests.last().unwrap()["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .map(|item| {
            item["output"]
                .as_str()
                .map_or_else(|| item["output"].to_string(), str::to_owned)
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs a real Chrome, a display and a non-root user"]
async fn live_native_browser_without_dsb() {
    let root = tempfile::tempdir().unwrap();
    let (page, submissions) = site();
    let (dsb, dsb_hits, sentinel) = sentinel().await;
    let stub_bin = stubs(root.path());
    let url = format!("{page}/form");
    let value = "中文 \"引号\"\n第二行";
    let submit = format!(
        "await page.goto(browserUse.args.url); await page.fill('#name', browserUse.args.v); await page.click('#go'); \
         await page.locator('#receipt').waitFor(); return await page.locator('#receipt').textContent()"
    );
    let unknown = "await page.evaluate(() => new Promise(() => {}))";
    let steps: Vec<String> = vec![
        responses_tool_call(
            "submit",
            "Browser",
            json!({"code": submit, "args": {"url": url, "v": value}, "state": true}),
        ),
        responses_tool_call(
            "reuse",
            "Browser",
            json!({"code": "return await page.locator('#receipt').textContent()", "ensure_page": false}),
        ),
        responses_tool_call(
            "vault",
            "Browser",
            json!({"code": "return 1", "args": {"p": "vault://site/password"}}),
        ),
        // An unknown outcome and a sibling click generated in the same batch.
        two_calls(
            (
                "unknown",
                json!({"code": unknown, "ensure_page": false, "timeout_ms": 1500}),
            ),
            (
                "sibling",
                json!({"code": "await page.click('#go')", "ensure_page": false}),
            ),
        ),
        // The same uncertain script again in the next response.
        responses_tool_call(
            "replay",
            "Browser",
            json!({"code": unknown, "ensure_page": false, "timeout_ms": 1500}),
        ),
        responses_tool_call(
            "check",
            "Browser",
            json!({"code": "return await page.evaluate(() => location.origin)", "ensure_page": false}),
        ),
        responses_text("checked"),
        responses_tool_call(
            "close",
            "Browser",
            json!({"code": "await browserUse.close({}); return 'closed'", "ensure_page": false}),
        ),
        responses_text("closed"),
    ];
    static STEPS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    STEPS.set(steps).unwrap();
    let server = ResponsesServer::scripted(|step| {
        STEPS
            .get()
            .unwrap()
            .get(step - 1)
            .cloned()
            .unwrap_or_else(|| responses_text("done"))
    })
    .await;
    write_responses_provider(root.path(), &server.url);
    let args = [
        "--provider",
        "responses-fixture",
        "--model",
        "fixture-model",
        "--allowed-tools",
        "Browser",
    ];
    let mut client = launch(root.path(), &args, &dsb, &stub_bin);
    client
        .send(user("Submit the local form once, then read it"))
        .await;
    let result = wait_result(&mut client, 180).await;
    assert_eq!(result["is_error"], false, "{result}");
    {
        let requests = server.requests.lock().unwrap();
        // Discovery: the tool is resident, with the native definition, and stable.
        let tools = requests[0]["tools"].to_string();
        let out = outputs(&requests);
        for (i, o) in out.iter().enumerate() {
            eprintln!("--- output {i}\n{o}");
        }
        eprintln!("resident tools: {:?}", responses_tool_names(&requests[0]));
        assert!(
            tools.contains("native backend") && !tools.contains("dsb -e"),
            "Browser is not resident with the native definition"
        );
        assert!(
            tools.contains("dc-browser-use-docs"),
            "the native definition points to its guide"
        );
        assert!(requests.iter().all(|r| r["tools"] == requests[0]["tools"]));
        assert!(
            !out[0].contains("Task binding:")
                && (out[0].contains(&format!("已收到：{}", value.replace('\n', "\\n")))
                    || out[0].contains("已收到：中文")),
            "{}",
            out[0]
        );
        assert!(out[0].contains("dcl native"), "state:true shows the title");
        assert!(
            !out[1].contains("Task binding") && out[1].contains("已收到：中文"),
            "reuse: {}",
            out[1]
        );
        // Refused before anything runs: by the Vault guard or the native check.
        assert!(
            !out[2].contains("run_script")
                && (out[2].contains("Vault") || out[2].contains("VAULT")),
            "vault: {}",
            out[2]
        );
        assert!(
            out[3].contains("OUTCOME_UNKNOWN") && out[3].contains("result is unknown"),
            "unknown: {}",
            out[3]
        );
        assert!(
            out[4].contains("OUTCOME_UNKNOWN") && !out[4].contains("run_script"),
            "sibling blocked: {}",
            out[4]
        );
        assert!(
            out[5].contains("OUTCOME_UNKNOWN") && !out[5].contains("run_script"),
            "replay blocked: {}",
            out[5]
        );
        assert!(
            out[6].contains("http://127.0.0.1:") && !out[6].contains("run_script"),
            "read-only check: {}",
            out[6]
        );
    }
    assert_eq!(
        submissions.load(Ordering::SeqCst),
        1,
        "one submission, the blocked replay never ran"
    );
    // Close in a new turn, after the recovery feedback.
    client.send(user("Close the page")).await;
    let closed = wait_result(&mut client, 60).await;
    assert_eq!(closed["is_error"], false, "{closed}");
    {
        let requests = server.requests.lock().unwrap();
        let out = outputs(&requests);
        assert!(out.last().unwrap().contains("closed"), "{out:?}");
    }
    assert!(client.finish().await.0.success());
    // Denied: the same dcl with Browser disallowed starts nothing.
    let denied_server = ResponsesServer::scripted(|step| match step {
        1 => responses_tool_call(
            "denied",
            "Browser",
            json!({"code": "await page.goto('about:blank')"}),
        ),
        _ => responses_text("done"),
    })
    .await;
    let denied_root = tempfile::tempdir().unwrap();
    write_responses_provider(denied_root.path(), &denied_server.url);
    let mut denied = launch(
        denied_root.path(),
        &[
            "--provider",
            "responses-fixture",
            "--model",
            "fixture-model",
            "--disallowed-tools",
            "Browser",
        ],
        &dsb,
        &stub_bin,
    );
    denied.send(user("Open a page")).await;
    let _ = wait_result(&mut denied, 60).await;
    assert!(denied.finish().await.0.success());
    let native_state = denied_root.path().join("data");
    let made: Vec<_> = walk(&native_state)
        .into_iter()
        .filter(|p| p.contains("browser-native"))
        .collect();
    assert!(made.is_empty(), "a denied call starts nothing: {made:?}");
    sentinel.abort();
    assert_eq!(
        dsb_hits.load(Ordering::SeqCst),
        0,
        "nothing reached the dsb address"
    );
    // dcl's system prompt reads `node --version` and `python3 --version` once
    // per process to describe the environment (crates/runtime/src/prompt).
    // Nothing else may run: no dsb, Java, Node script or Python program.
    let stub_log = std::fs::read_to_string(root.path().join("stub-calls.log")).unwrap_or_default();
    let unexpected: Vec<_> = stub_log
        .lines()
        .filter(|line| !matches!(*line, "node --version" | "python3 --version"))
        .collect();
    assert!(unexpected.is_empty(), "stubs ran: {unexpected:?}");
    eprintln!(
        "environment probes seen: {:?}",
        stub_log.lines().collect::<Vec<_>>()
    );
}

/// A ToolScript drives the session's page through the session's own host;
/// the Vault stays with direct calls.
#[tokio::test]
#[ignore = "needs a real Chrome, a display and a non-root user"]
async fn live_native_browser_in_toolscript() {
    let root = tempfile::tempdir().unwrap();
    let (page, _submissions) = site();
    let (dsb, dsb_hits, sentinel) = sentinel().await;
    let stub_bin = stubs(root.path());
    let source = r#"
const opened = await tools.call("Browser", {code: "await page.goto(browserUse.args.url); return await page.title()", args: {url: args.url}});
let vault = "NOT_REFUSED";
try { await tools.call("Browser", {code: "return 1", args: {p: "vault://site/password"}, ensure_page: false}); }
catch (error) { vault = String(error.message || error.code || error); }
return {opened, vault};
"#;
    let steps: Vec<String> = vec![
        responses_tool_call("load", "ToolLoad", json!({"names": ["ToolScript"]})),
        responses_tool_call(
            "script",
            "ToolScript",
            json!({"source": source, "args": {"url": format!("{page}/form")}}),
        ),
        responses_tool_call(
            "after",
            "Browser",
            json!({"code": "return await page.title()", "ensure_page": false}),
        ),
        responses_tool_call(
            "close",
            "Browser",
            json!({"code": "await browserUse.close({}); return 'closed'", "ensure_page": false}),
        ),
        responses_text("done"),
    ];
    static STEPS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    STEPS.set(steps).unwrap();
    let server = ResponsesServer::scripted(|step| {
        STEPS
            .get()
            .unwrap()
            .get(step - 1)
            .cloned()
            .unwrap_or_else(|| responses_text("done"))
    })
    .await;
    write_responses_provider(root.path(), &server.url);
    let args = [
        "--provider",
        "responses-fixture",
        "--model",
        "fixture-model",
        "--allowed-tools",
        "Browser",
        "ToolScript",
        "ToolLoad",
    ];
    let mut client = launch(root.path(), &args, &dsb, &stub_bin);
    client.send(user("Open the form from a script")).await;
    let result = wait_result(&mut client, 180).await;
    assert_eq!(result["is_error"], false, "{result}");
    {
        let requests = server.requests.lock().unwrap();
        let out = outputs(&requests);
        for (i, o) in out.iter().enumerate() {
            eprintln!("--- output {i}\n{o}");
        }
        let script = &out[1];
        assert!(script.contains("dcl native"), "the script opened the page: {script}");
        assert!(
            !script.contains("NOT_REFUSED") && script.contains("Vault"),
            "no Vault in a script: {script}"
        );
        assert!(out[2].contains("dcl native"), "the direct call sees the same page: {}", out[2]);
        assert!(out[3].contains("closed"), "{}", out[3]);
    }
    assert!(client.finish().await.0.success());
    sentinel.abort();
    assert_eq!(dsb_hits.load(Ordering::SeqCst), 0);
}

fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        out.push(path.display().to_string());
        if path.is_dir() {
            out.extend(walk(&path));
        }
    }
    out
}

async fn wait_result(client: &mut Client, seconds: u64) -> Value {
    tokio::time::timeout(Duration::from_secs(seconds), async {
        loop {
            let line = client
                .output
                .next_line()
                .await
                .unwrap()
                .expect("CLI ended before a result");
            let frame: Value =
                serde_json::from_str(&line).unwrap_or_else(|_| panic!("Non-JSON stdout: {line}"));
            if frame["type"] == "result" {
                return frame;
            }
        }
    })
    .await
    .expect("no result in time")
}

fn two_calls(first: (&str, Value), second: (&str, Value)) -> String {
    let item = |(id, arguments): (&str, Value)| json!({"type":"function_call","id":format!("fc-{id}"),"call_id":id,"name":"Browser","arguments":arguments.to_string()});
    let (a, b) = (item(first), item(second));
    [
        json!({"type":"response.output_item.done","item":a}),
        json!({"type":"response.output_item.done","item":b}),
        json!({"type":"response.completed","response":{"id":"r","model":"fixture-model","status":"completed","output":[a,b],"usage":{"input_tokens":20,"output_tokens":10,"total_tokens":30}}}),
    ]
    .into_iter()
    .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap_or_default()))
    .collect()
}
