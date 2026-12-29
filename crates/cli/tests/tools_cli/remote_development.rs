//! `dcl --ssh` with a stand-in for the ssh client: the "host" is another home
//! directory on this computer, where an installed dcl serves as the agent.
use super::*;
use ssh_host::{program, Agents, SSH};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[path = "../support/ssh_host.rs"]
mod ssh_host;

const MCP: &str = r#"
const lines = require('node:readline').createInterface({input: process.stdin});
lines.on('line', line => {
  const {id, method} = JSON.parse(line);
  if (id === undefined) return;
  let result = {};
  if (method === 'initialize') result = {protocolVersion: '2024-11-05', capabilities: {tools: {}}, serverInfo: {name: 'probe', version: '1'}};
  if (method === 'tools/list') result = {tools: [{name: 'where', description: 'where', inputSchema: {type: 'object'}}]};
  if (method === 'tools/call') result = {content: [{type: 'text', text: `host=${process.env.ON_HOST} token=${process.env.TOKEN} in ${process.cwd()}`}]};
  process.stdout.write(JSON.stringify({jsonrpc: '2.0', id, result}) + '\n');
});
"#;

#[tokio::test]
async fn tools_mentions_and_mcp_servers_of_a_remote_project_work_on_the_host() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let [data, here, bin, host] = ["data", "here", "bin", "host"].map(|name| root.join(name));
    let project = host.join("srv/my app");
    for directory in [&data, &here, &bin, &project] {
        fs::create_dir_all(directory).unwrap();
    }
    let known = root.join("known_hosts");
    fs::write(&known, "box ssh-ed25519 AAAA\n").unwrap();
    program(&bin.join("ssh"), SSH);
    program(&bin.join("ssh-keygen"), "#!/bin/sh\necho known\n");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_dcl"), bin.join("dcl")).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    fs::write(host.join(".profile"), format!("export PATH='{path}'\necho noise\n")).unwrap();
    fs::write(project.join("notes.txt"), "remote notes\n").unwrap();
    fs::write(project.join("AGENTS.md"), "remote-instructions-marker\n").unwrap();
    fs::write(project.join("server.cjs"), MCP).unwrap();
    let servers = json!({"mcpServers":{"probe":{
        "command":"node", "args":["server.cjs"], "env":{"TOKEN":"a 'quoted' value"}
    }}});
    fs::write(data.join("mcp-servers.json"), servers.to_string()).unwrap();
    let own = data.join("skills/own.txt");
    fs::create_dir_all(own.parent().unwrap()).unwrap();
    fs::write(&own, "text of this computer\n").unwrap();
    tool_loading::enable(&data, &["ApplyPatch"]);
    let _agents = Agents(host.clone());

    let calls = vec![
        ("Bash", json!({"command":"echo \"$ON_HOST\"; mkdir -p sub && cd sub && pwd"})),
        ("Bash", json!({"command":"pwd"})),
        ("Read", json!({"file_path":"notes.txt"})),
        ("Write", json!({"file_path":"made.txt","content":"by dcl"})),
        ("mcp__probe__where", json!({})),
        // Files of both computers in one call.
        ("Read", json!({"files":[
            {"file_path":"notes.txt"}, {"file_path":own}, {"file_path":"made.txt"}
        ]})),
        ("Bash", json!({"command":"echo streamed-once; echo to-stderr >&2; exit 3"})),
        ("ApplyPatch", json!({"patch":"*** Begin Patch\n*** Update File: made.txt\n@@\n-by dcl\n+by patch\n*** End Patch\n"})),
    ];
    let (mock, base, _server) = serve("openai", calls).await;
    let mut command = cli_command(&data, &here, &base, "openai", "bypass", "fixture");
    command
        .env("PATH", &path)
        .env("FAKE_HOME", &host)
        .env("FAKE_KNOWN", &known)
        .arg("--ssh")
        .arg(format!("box:{}", project.display()))
        .args(["--", "Look at @notes.txt"]);
    let output = finish(command).await;
    let requests = mock.requests.lock().unwrap();
    let first = requests[0]["messages"].to_string();
    assert!(first.contains("remote-instructions-marker"), "{first}");
    assert!(first.contains("mentioned-file") && first.contains("remote notes"), "{first}");
    assert!(first.contains("Browser runs on the user's computer as well"), "{first}");
    let messages = requests.last().unwrap()["messages"].as_array().unwrap();
    let results: Vec<&str> = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["content"].as_str().unwrap())
        .collect();
    assert_eq!(results.len(), 8, "{}", String::from_utf8_lossy(&output.stderr));
    let sub = project.join("sub");
    assert!(results[0].contains("yes"), "{}", results[0]);
    assert!(results[1].contains(sub.to_str().unwrap()), "{}", results[1]);
    assert!(results[2].contains("remote notes"), "{}", results[2]);
    assert_eq!(fs::read_to_string(project.join("made.txt")).unwrap().trim_end(), "by patch");
    let places = ["remote notes", "text of this computer", "by dcl"]
        .map(|text| results[5].find(text).unwrap_or_else(|| panic!("{text}: {}", results[5])));
    assert!(places.is_sorted(), "{}", results[5]);
    for text in ["streamed-once", "to-stderr", "3"] {
        assert!(results[6].contains(text), "{}", results[6]);
    }
    let place = format!("host=yes token=a 'quoted' value in {}", project.display());
    assert!(results[4].contains(&place), "{}", results[4]);

    // Nothing of the project is copied here except what the prompt needs.
    let stand_in = fs::read_dir(data.join("remote")).unwrap().next().unwrap().unwrap().path();
    let files = fs::read_to_string(stand_in.join("files.json")).unwrap();
    assert!(files.contains("notes.txt"), "{files}");
    assert!(!stand_in.join("my app/made.txt").exists());
    assert_eq!(fs::read_dir(&here).unwrap().count(), 0);
}

#[tokio::test]
async fn two_sources_copy_the_agent_to_a_host_without_dcl_at_the_same_time() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let [here, bin, host] = ["here", "bin", "host"].map(|name| root.join(name));
    // Both relays must find the same private socket even beyond sun_path.
    let host = host.join("long-home-".repeat(12));
    let project = host.join("app");
    for directory in [&here, &bin, &project] {
        fs::create_dir_all(directory).unwrap();
    }
    let known = root.join("known_hosts");
    fs::write(&known, "box ssh-ed25519 AAAA\n").unwrap();
    program(&bin.join("ssh"), SSH);
    program(&bin.join("ssh-keygen"), "#!/bin/sh\necho known\n");
    fs::write(host.join(".profile"), format!("export PATH='{}:/usr/bin:/bin'\n", bin.display())).unwrap();
    // Copied like the real file, but small.
    let agent = root.join("agent");
    program(&agent, &format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_dcl")));
    let _agents = Agents(host.clone());

    let run = |name: &'static str| {
        let (data, here, path) = (root.join(name), here.clone(), bin.clone());
        let (host, known, agent, project) = (host.clone(), known.clone(), agent.clone(), project.clone());
        async move {
            fs::create_dir_all(&data).unwrap();
            let (mock, base, _server) =
                serve("openai", vec![("Bash", json!({"command":"echo \"on $ON_HOST\""}))]).await;
            let mut command = cli_command(&data, &here, &base, "openai", "bypass", "fixture");
            command
                .env("PATH", format!("{}:{}", path.display(), std::env::var("PATH").unwrap()))
                .env("FAKE_HOME", &host)
                .env("FAKE_KNOWN", &known)
                .env("DEEPSEEK_CODE_REMOTE_BINARY", &agent)
                .arg("--ssh")
                .arg(format!("box:{}", project.display()))
                .args(["--", "go"]);
            let output = finish(command).await;
            let requests = mock.requests.lock().unwrap();
            let last = requests.last().map(|body| body["messages"].to_string()).unwrap_or_default();
            assert!(last.contains("on yes"), "{last} {}", String::from_utf8_lossy(&output.stderr));
        }
    };
    tokio::join!(run("one"), run("two"));
    let installed: Vec<_> = fs::read_dir(host.join(".deepseek-code/remote-agent"))
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().join("dcl").is_file())
        .collect();
    assert_eq!(installed.len(), 1);
    assert_eq!(fs::read(installed[0].path().join("dcl")).unwrap(), fs::read(&agent).unwrap());
    let left: Vec<_> = fs::read_dir(installed[0].path())
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".gz"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// A command runs in the sandbox of the host unless Full Access is on or the
/// call, allowed as on this computer, asks to run outside of it.
#[tokio::test]
async fn full_access_and_unsandboxed_calls_reach_the_host() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let [data, here, bin, host] = ["data", "here", "bin", "host"].map(|name| root.join(name));
    let project = host.join("app");
    for directory in [&data, &here, &bin, &project] {
        fs::create_dir_all(directory).unwrap();
    }
    let known = root.join("known_hosts");
    fs::write(&known, "box ssh-ed25519 AAAA\n").unwrap();
    program(&bin.join("ssh"), SSH);
    program(&bin.join("ssh-keygen"), "#!/bin/sh\necho known\n");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_dcl"), bin.join("dcl")).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    fs::write(host.join(".profile"), format!("export PATH='{path}'\n")).unwrap();
    let _agents = Agents(host.clone());

    // A sandboxed command has a mount namespace of its own.
    let own = fs::read_link("/proc/self/ns/mnt").unwrap().display().to_string();
    let usable = std::process::Command::new("bwrap")
        .args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--unshare-user", "--unshare-pid", "/bin/true"])
        .status()
        .is_ok_and(|status| status.success());
    let outside = json!({"command":"/bin/readlink /proc/self/ns/mnt","dangerouslyDisableSandbox":true});
    let plain = json!({"command":"/bin/readlink /proc/self/ns/mnt"});
    let cases: [(&str, &[&str], &serde_json::Value, bool); 4] = [
        ("bypass", &["--yolo"], &plain, false),
        ("bypass", &["--yolo"], &outside, false),
        // The agent that served Full Access still sandboxes other sessions.
        ("bypass", &[], &plain, true),
        ("ask", &["--allowed-tools", "Bash"], &outside, false),
    ];
    for (mode, options, call, sandboxed) in cases {
        let (mock, base, _server) = serve("openai", vec![("Bash", call.clone())]).await;
        let mut command = cli_command(&data, &here, &base, "openai", mode, "fixture");
        command
            .env("PATH", &path)
            .env("FAKE_HOME", &host)
            .env("FAKE_KNOWN", &known)
            .args(options)
            .arg("--ssh")
            .arg(format!("box:{}", project.display()))
            .args(["--", "go"]);
        let output = finish(command).await;
        let requests = mock.requests.lock().unwrap();
        let messages = requests.last().unwrap()["messages"].as_array().unwrap();
        let result = messages.iter().rfind(|message| message["role"] == "tool");
        let result = result.map(|message| message["content"].to_string()).unwrap_or_default();
        let shown = format!("{mode} {options:?} {call}: {result} {}", String::from_utf8_lossy(&output.stderr));
        assert!(result.contains("mnt:["), "{shown}");
        assert_eq!(!result.contains(&own), sandboxed && usable, "{shown}");
    }
}

/// `host` chooses the computer of a file, a search or a browser. Without it,
/// files of the data directory are found here and everything else there.
#[ignore = "the dsb backend: reworked in Task 9"]
#[tokio::test]
async fn files_searches_and_the_browser_work_on_the_computer_that_a_call_names() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let [data, here, bin, host] = ["data", "here", "bin", "host"].map(|name| root.join(name));
    let project = host.join("app");
    for directory in [&data, &here, &bin, &project] {
        fs::create_dir_all(directory).unwrap();
    }
    let known = root.join("known_hosts");
    fs::write(&known, "box ssh-ed25519 AAAA\n").unwrap();
    program(&bin.join("ssh"), SSH);
    program(&bin.join("ssh-keygen"), "#!/bin/sh\necho known\n");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_dcl"), bin.join("dcl")).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let (browser, scripts) = dsb().await;
    fs::write(host.join(".profile"), format!("export PATH='{path}' DSB_BASE_URL='{browser}'\n")).unwrap();
    fs::write(project.join("there.txt"), "needle there\n").unwrap();
    fs::write(here.join("here.txt"), "needle here\n").unwrap();
    let own = data.join("skills/own.txt");
    fs::create_dir_all(own.parent().unwrap()).unwrap();
    fs::write(&own, "needle own\n").unwrap();
    tool_loading::enable(&data, &["Browser"]);
    let _agents = Agents(host.clone());

    let calls = vec![
        ("ToolLoad", json!({"names":["Browser"]})),
        // The data directory needs no `host`, also as one of several searches.
        ("Glob", json!({"searches":[{"pattern":"*.txt"}, {"pattern":"*.txt","path":own.parent().unwrap()}]})),
        ("Grep", json!({"searches":[{"pattern":"needle","output_mode":"content"},
            {"pattern":"needle","output_mode":"content","path":here,"host":"local"}]})),
        ("Read", json!({"file_path":here.join("here.txt"),"host":"local"})),
        ("Read", json!({"file_path":"here.txt","host":"local"})),
        ("Glob", json!({"pattern":"*","path":"/no/such/folder"})),
        ("Browser", json!({"code":"return 1","host":"remote","ensure_page":false})),
        ("Browser", json!({"code":"return 2","host":"remote","ensure_page":false,"args":{"p":"vault://a/b"}})),
        ("Browser", json!({"code":"lose the answer","host":"remote","ensure_page":false})),
        ("Browser", json!({"code":"return 3","host":"remote","ensure_page":false})),
    ];
    let (mock, base, _server) = serve("openai", calls).await;
    let mut command = cli_command(&data, &here, &base, "openai", "bypass", "fixture");
    command
        .env("PATH", &path)
        .env("FAKE_HOME", &host)
        .env("FAKE_KNOWN", &known)
        // Nothing answers here, so a script that ran did so on the host.
        .env("DSB_BASE_URL", "http://127.0.0.1:9")
        .env("DSB_AUTO_START", "0")
        .arg("--ssh")
        .arg(format!("box:{}", project.display()))
        .args(["--", "go"]);
    let output = finish(command).await;
    let requests = mock.requests.lock().unwrap();
    let last = requests.last().unwrap();
    let schema = |name: &str| {
        let tools = last["tools"].as_array().unwrap();
        let tool = tools.iter().find(|tool| tool["function"]["name"] == name).unwrap();
        tool["function"]["parameters"]["properties"].clone()
    };
    for name in ["Read", "Glob", "Grep", "Browser"] {
        assert!(schema(name)["host"].to_string().contains("box"), "{name}");
    }
    assert!(schema("Bash").get("host").is_none());
    let results: Vec<&str> = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["content"].as_str().unwrap())
        .collect();
    assert_eq!(results.len(), 10, "{}", String::from_utf8_lossy(&output.stderr));
    let places = |result: &str, texts: [&str; 4]| {
        let found = texts.map(|text| result.find(text).unwrap_or_else(|| panic!("{text}: {result}")));
        assert!(found.is_sorted(), "{result}");
    };
    places(results[1], ["[1]", "there.txt", "[2]", "own.txt"]);
    places(results[2], ["host=remote", "needle there", "host=local", "needle here"]);
    assert!(results[3].contains("needle here"), "{}", results[3]);
    assert!(results[4].contains("absolute path"), "{}", results[4]);
    assert!(results[5].contains("does not exist") && results[5].contains("remote host `box`"), "{}", results[5]);
    assert!(results[6].contains("from the host"), "{}", results[6]);
    assert!(results[7].contains("only in the Browser on the user's computer"), "{}", results[7]);
    assert!(results[8].contains("OUTCOME_UNKNOWN"), "{}", results[8]);
    // An uncertain action is not followed by another script.
    assert!(!results[9].contains("from the host"), "{}", results[9]);
    let scripts = scripts.lock().unwrap();
    assert_eq!(scripts[..2], ["return 1", "lose the answer"], "{scripts:?}");
    assert!(scripts[2..].iter().all(|code| code.contains("location.origin")), "{scripts:?}");
}

/// The browser service of the host.
async fn dsb() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use axum::{routing::{get, post}, Json, Router};
    let scripts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = scripts.clone();
    let command = move |Json(body): Json<serde_json::Value>| async move {
        let code = body["params"]["code"].as_str().unwrap_or_default().to_owned();
        seen.lock().unwrap().push(code.clone());
        Json(if code == "return 1" {
            json!({"ok":true,"data":{"result":"from the host"}})
        } else {
            json!({"ok":false,"msg":"lost","data":{"actionStatus":"unknown"}})
        })
    };
    let health = || async { Json(json!({"ok":true,"data":{"name":"playwright-server"}})) };
    let tasks = || async { Json(json!({"ok":true,"data":{"tasks":[]}})) };
    let app = Router::new()
        .route("/playwright/health", get(health))
        .route("/playwright/tasks", get(tasks))
        .route("/playwright/command", post(command));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, scripts)
}
