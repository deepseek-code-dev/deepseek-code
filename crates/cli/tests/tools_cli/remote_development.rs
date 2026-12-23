//! `dcl --ssh` with a stand-in for the ssh client: the "host" is another home
//! directory on this computer, where an installed dcl serves as the agent.
use super::*;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

const SSH: &str = r#"#!/bin/sh
# Options up to the host, then `-- command`.
for word; do case $word in
  -G) echo "hostname box"; echo "userknownhostsfile $FAKE_KNOWN"; exit 0;;
  check|exit|ControlMaster=yes) exit 0;;
esac; done
while [ "$1" != -- ]; do shift; done
echo connection >>"$FAKE_HOME/connections"
HOME=$FAKE_HOME ON_HOST=yes SHELL=/bin/sh exec sh -c "$2"
"#;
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

/// The agent outlives its connection on purpose, so the test has to end it.
struct Agents(PathBuf);
impl Drop for Agents {
    fn drop(&mut self) {
        let home = format!("HOME={}", self.0.display());
        for process in fs::read_dir("/proc").unwrap().flatten() {
            let read = |name| fs::read(process.path().join(name)).unwrap_or_default();
            let serves = read("cmdline").split(|b| *b == 0).any(|word| word == b"--serve");
            if serves && read("environ").split(|b| *b == 0).any(|word| word == home.as_bytes()) {
                let _ = std::process::Command::new("kill").arg(process.file_name()).status();
            }
        }
    }
}

fn program(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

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
    let _agents = Agents(host.clone());

    let calls = vec![
        ("Bash", json!({"command":"echo \"$ON_HOST\"; mkdir -p sub && cd sub && pwd"})),
        ("Bash", json!({"command":"pwd"})),
        ("Read", json!({"file_path":"notes.txt"})),
        ("Write", json!({"file_path":"made.txt","content":"by dcl"})),
        ("mcp__probe__where", json!({})),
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
    let messages = requests.last().unwrap()["messages"].as_array().unwrap();
    let results: Vec<&str> = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["content"].as_str().unwrap())
        .collect();
    assert_eq!(results.len(), 5, "{}", String::from_utf8_lossy(&output.stderr));
    let sub = project.join("sub");
    assert!(results[0].contains("yes"), "{}", results[0]);
    assert!(results[1].contains(sub.to_str().unwrap()), "{}", results[1]);
    assert!(results[2].contains("remote notes"), "{}", results[2]);
    assert_eq!(fs::read_to_string(project.join("made.txt")).unwrap(), "by dcl");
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
