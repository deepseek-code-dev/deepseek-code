//! Ctrl+C reaches every process of the terminal's foreground group. In a remote
//! project it has to end the command on the host, not only the local wait.
use super::linux_terminal::{write_provider, Terminal};
use portable_pty::CommandBuilder;
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

#[path = "../support/ssh_host.rs"]
mod ssh_host;

fn alive(pid: &str) -> bool {
    // A process that ended stays as a zombie until its parent reads its status.
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| !stat.rsplit_once(')').unwrap().1.trim_start().starts_with('Z'))
}

async fn until(tty: &mut Terminal, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        let shown = String::from_utf8_lossy(&tty.transcript).into_owned();
        assert!(Instant::now() < deadline, "{what}: {shown}");
        tty.pump(true);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Starts a long command on the host and returns its process.
async fn run(tty: &mut Terminal, file: &Path) -> String {
    let name = file.file_name().unwrap().to_str().unwrap();
    tty.submit(&format!("!echo $$ >{name}; sleep 60; true"), false).await;
    let pid = || fs::read_to_string(file).unwrap_or_default().trim().to_owned();
    until(tty, "the command did not start", || !pid().is_empty()).await;
    assert!(alive(&pid()));
    pid()
}

#[tokio::test]
async fn ctrl_c_ends_the_first_copy_to_a_host() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let [data, here, bin, host] = ["data", "here", "bin", "host"].map(|name| root.join(name));
    for directory in [&data, &here, &bin, &host] {
        fs::create_dir_all(directory).unwrap();
    }
    write_provider(&data, "http://127.0.0.1:9");
    let known = root.join("known_hosts");
    fs::write(&known, "box ssh-ed25519 AAAA\n").unwrap();
    ssh_host::program(&bin.join("ssh"), ssh_host::SSH);
    ssh_host::program(&bin.join("ssh-keygen"), "#!/bin/sh\necho known\n");
    // A slow link: the host never finishes reading the file.
    ssh_host::program(
        &bin.join("cat"),
        "#!/bin/sh\necho $$ >\"$HOME/copying\"\nexec sleep 60\n",
    );
    fs::write(host.join(".profile"), "export PATH=/usr/bin:/bin\n").unwrap();
    let agent = root.join("agent");
    ssh_host::program(&agent, "#!/bin/sh\nexit 1\n");

    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_dcl"));
    command.args(["--ssh", "box:/"]);
    let mut command = Terminal::command(command, &here, &data, &root.join("coord"), true, false);
    command.env(
        "PATH",
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    );
    command.env("FAKE_HOME", &host);
    command.env("FAKE_KNOWN", &known);
    command.env("DEEPSEEK_CODE_REMOTE_BINARY", &agent);
    let mut tty = Terminal::spawn(command);
    tty.wait_output(b"box:~/.deepseek-code/remote-agent/", true)
        .await;
    tty.wait_output(b"Copying dcl to the host: ", true).await;
    let copying = || {
        fs::read_to_string(host.join("copying"))
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    until(&mut tty, "the copy did not start", || !copying().is_empty()).await;
    tty.send(b"\x03");
    tty.wait_output(b"continues the copy", true).await;
    let dcl = tty.pid().to_string();
    until(&mut tty, "dcl kept running", || !alive(&dcl)).await;
}

#[tokio::test]
async fn opening_a_folder_of_a_host_never_blanks_the_list() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let [data, here, bin, host] = ["data", "here", "bin", "host"].map(|name| root.join(name));
    for directory in [
        &data,
        &here,
        &bin,
        &host.join("alpha/inner"),
        &host.join("beta"),
    ] {
        fs::create_dir_all(directory).unwrap();
    }
    write_provider(&data, "http://127.0.0.1:9");
    let known = root.join("known_hosts");
    fs::write(&known, "box ssh-ed25519 AAAA\n").unwrap();
    ssh_host::program(&bin.join("ssh"), ssh_host::SSH);
    ssh_host::program(&bin.join("ssh-keygen"), "#!/bin/sh\necho known\n");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_dcl"), bin.join("dcl")).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    fs::write(host.join(".profile"), format!("export PATH='{path}'\n")).unwrap();
    let _agents = ssh_host::Agents(host.clone());

    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_dcl"));
    command.args(["--ssh", "box"]);
    let mut command = Terminal::command(command, &here, &data, &root.join("coord"), true, false);
    command.env("PATH", &path);
    command.env("FAKE_HOME", &host);
    command.env("FAKE_KNOWN", &known);
    let mut tty = Terminal::spawn(command);
    tty.wait_output(b"beta", true).await;
    tty.clear_output();
    tty.send(b"alpha");
    tty.wait_output(b"alpha", true).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    tty.pump(true);
    tty.clear_output();
    tty.send(b"\r");
    tty.wait_output(b"inner", true).await;
    let shown = String::from_utf8_lossy(&tty.transcript).into_owned();
    // Rows are replaced one by one: nothing is erased and nothing scrolls.
    for clear in ["\x1b[J", "\x1b[2J", "\x1b[?1049", "\n"] {
        assert!(!shown.contains(clear), "{clear:?} in {shown:?}");
    }
    tty.send(b"\x1b");
    let dcl = tty.pid().to_string();
    until(&mut tty, "dcl kept running", || !alive(&dcl)).await;
}

#[tokio::test]
async fn ctrl_c_ends_a_command_on_the_host_even_when_the_connection_is_lost() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let [data, here, bin, host] = ["data", "here", "bin", "host"].map(|name| root.join(name));
    let project = host.join("app");
    for directory in [&data, &here, &bin, &project] {
        fs::create_dir_all(directory).unwrap();
    }
    write_provider(&data, "http://127.0.0.1:9");
    let known = root.join("known_hosts");
    fs::write(&known, "box ssh-ed25519 AAAA\n").unwrap();
    ssh_host::program(&bin.join("ssh"), ssh_host::SSH);
    ssh_host::program(&bin.join("ssh-keygen"), "#!/bin/sh\necho known\n");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_dcl"), bin.join("dcl")).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    fs::write(host.join(".profile"), format!("export PATH='{path}'\n")).unwrap();
    let _agents = ssh_host::Agents(host.clone());

    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_dcl"));
    command.arg("--ssh");
    command.arg(format!("box:{}", project.display()));
    let mut command =
        Terminal::command(command, &here, &data, &root.join("coord"), true, false);
    command.env("PATH", &path);
    command.env("FAKE_HOME", &host);
    command.env("FAKE_KNOWN", &known);
    let mut tty = Terminal::spawn(command);
    tty.wait_output(b"I trust", true).await;
    tty.send(b"\x1b[B");
    tokio::time::sleep(Duration::from_millis(300)).await;
    tty.clear_output();
    tty.send(b"\r");
    tty.wait_output(b"| box:", true).await;
    let connections = || fs::read_to_string(host.join("connections")).unwrap().lines().count();

    // A new conversation stays in the remote project and says so.
    tty.clear_output();
    tty.submit("/new", false).await;
    tty.wait_output(b"Runs on the remote host: box:", true).await;
    let shown = tty.transcript.windows(8).rposition(|text| text == b"Runs on ").unwrap();
    tty.wait_output_since(shown, b"| box:", true).await;

    let first = run(&mut tty, &project.join("first")).await;
    let before = connections();
    tty.send(b"\x03");
    until(&mut tty, "the command kept running on the host", || !alive(&first)).await;
    tty.wait_output(b"Interrupted", true).await;
    // Keys sent before the prompt is back are not a submitted line.
    let ended = tty.transcript.windows(11).rposition(|text| text == b"Interrupted").unwrap();
    tty.wait_output_since(ended, b"| box:", true).await;
    assert_eq!(connections(), before, "Ctrl+C also ended the connection");

    // The link fails, and the command is stopped before it is back.
    let second = run(&mut tty, &project.join("second")).await;
    fs::write(host.join("down"), "").unwrap();
    let mut cut = 0;
    for task in fs::read_dir(format!("/proc/{}/task", tty.pid())).unwrap().flatten() {
        let children = fs::read_to_string(task.path().join("children")).unwrap_or_default();
        for pid in children.split_whitespace() {
            let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            if String::from_utf8_lossy(&line).contains("remote-agent") {
                cut += unsafe { i32::from(libc::kill(pid.parse().unwrap(), libc::SIGKILL) == 0) };
            }
        }
    }
    assert!(cut > 0, "no connection to cut");
    tty.send(b"\x03");
    tty.wait_output(b"Interrupted", true).await;
    assert!(alive(&second), "the command ended without a connection");
    fs::remove_file(host.join("down")).unwrap();
    until(&mut tty, "the stop request was lost", || !alive(&second)).await;
}
