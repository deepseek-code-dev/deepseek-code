//! The commands that brush has built in also work when the shell is the system's.
use super::*;
use std::fs;

fn results(request: &Value) -> Vec<String> {
    let messages = request["messages"].as_array().unwrap();
    messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["content"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_system_shell_runs_todo_mcp_and_file_commands() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (data, workspace) = (root.join("data"), root.join("ws"));
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&data).unwrap();
    fs::write(workspace.join("notes.txt"), "first\nsecond\n").unwrap();
    let server = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../runtime/tests/fixtures/live-mcp.cjs"
    );
    let servers = json!({"mcpServers":{"live":{
        "command":"node", "args":[server], "env":{"REVISION":"fixture tool"}
    }}});
    fs::write(data.join("mcp-servers.json"), servers.to_string()).unwrap();

    let bash = |command: &str| ("Bash", json!({"shell":"bash", "command":command}));
    let calls = vec![
        bash("dc-todo-write --completed \"a b\" --pending \"it's \\$x\" >/dev/null && dc-todo-read; echo \"status $?\""),
        bash("echo '[{\"content\":\"piped\",\"status\":\"pending\"}]' | dc-todo-write --stdin"),
        bash("live__probe --help; for i in 1 2; do live__probe | grep -c '^[0-9]*$'; done"),
        bash("dc-read notes.txt --limit 1; rg -c second notes.txt"),
        bash("dc-vault status; echo \"status $?\""),
    ];
    let (mock, base, _server) = serve("openai", calls).await;
    let mut command = cli_command(&data, &workspace, &base, "openai", "bypass", "fixture");
    command.arg("-C").arg(&workspace);
    command.args(["--sandbox", "danger-full-access", "--", "Run them"]);
    let output = finish(command).await;
    let requests = mock.requests.lock().unwrap();
    let results = results(requests.last().unwrap());
    assert_eq!(
        results.len(),
        5,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let check = |index: usize, parts: &[&str]| {
        for part in parts {
            let result = &results[index];
            assert!(
                result.contains(part),
                "call {index} lacks {part:?}: {result}"
            );
        }
    };
    check(0, &["[x] a b", "[ ] it's $x", "status 0"]);
    check(1, &["[ ] piped"]);
    check(2, &["Usage: live__probe", "fixture tool", "1\n1"]);
    check(3, &["first", "1"]);
    // Only an interactive session can reach the Vault.
    check(4, &["dc-vault:", "status 1"]);
}

/// The sandbox keeps commands from writing the data directory, which holds the
/// list, so the command has to ask the session.
#[tokio::test]
#[cfg(target_os = "linux")]
async fn a_sandboxed_command_updates_the_todo_list() {
    if !deepseek_code_core::tools::sandbox::backend_usable() {
        eprintln!("skipping the sandboxed todo test: bubblewrap unavailable");
        return;
    }
    // The system temp directory stays writable in the sandbox.
    let temp = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (data, workspace) = (root.join("data"), root.join("ws"));
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&data).unwrap();
    let bash = |command: String| ("Bash", json!({"command":command}));
    let calls = vec![
        bash(format!(
            "touch {}/denied; echo \"touch $?\"",
            data.display()
        )),
        bash("true && dc-todo-write --completed one --in-progress two".into()),
        bash("dc-todo-read".into()),
    ];
    let (mock, base, _server) = serve("openai", calls).await;
    let mut command = cli_command(&data, &workspace, &base, "openai", "auto", "fixture");
    command.arg("-C").arg(&workspace);
    command.args(["--sandbox", "workspace-write", "--", "Run them"]);
    let output = finish(command).await;
    let requests = mock.requests.lock().unwrap();
    let results = results(requests.last().unwrap());
    let all = format!("{results:#?}\n{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(results.len(), 3, "{all}");
    assert!(
        results[0].contains("touch 1") && !data.join("denied").exists(),
        "{all}"
    );
    assert!(
        results[1].contains("[>] two") && !results[1].contains("readonly"),
        "{all}"
    );
    assert!(
        results[2].contains("[x] one") && results[2].contains("[>] two"),
        "{all}"
    );
}

#[tokio::test]
#[cfg(unix)]
async fn dc_lsp_shells_and_toolscript_worker_reuse_the_session_server_before_toolload() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (data, workspace) = (root.join("data"), root.join("ws"));
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&data).unwrap();
    fs::write(workspace.join("sample.py"), "abc = 1").unwrap();
    let server = root.join("pylsp");
    fs::write(
        &server,
        concat!(
            "#!/usr/bin/env python3\n",
            include_str!("../../../runtime/tests/fixtures/bridge-lsp.py")
        ),
    )
    .unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o700)).unwrap();
    let calls = ["brush", "bash"].map(|shell| ("Bash", json!({"shell":shell,
        "command":"dc-lsp hover sample.py 1 1 | python3 -I -c 'import json,sys;print(json.load(sys.stdin)[\"result\"][\"contents\"])'"
    })));
    let mut calls = calls.to_vec();
    calls.push(("ToolScript", json!({
        "source": "const typed = await tools.lsp(args); const raw = await tools.call('LSP', args); return 'pid=' + typed.result.contents + '/' + JSON.parse(raw).result.contents;",
        "args": {"operation":"hover","filePath":"sample.py","line":1,"character":1}
    })));
    let (mock, base, _server) = serve("openai", calls).await;
    let mut command = cli_command(&data, &workspace, &base, "openai", "bypass", "fixture");
    let path = std::env::var_os("PATH").unwrap();
    command.env(
        "PATH",
        std::env::join_paths(std::iter::once(root).chain(std::env::split_paths(&path))).unwrap(),
    );
    command.arg("-C").arg(&workspace);
    command.args(["--sandbox", "danger-full-access", "--", "Query the file"]);
    finish(command).await;
    let requests = mock.requests.lock().unwrap();
    let outputs = results(requests.last().unwrap());
    assert_eq!(outputs.len(), 3, "{outputs:?}");
    let pids: Vec<_> = outputs[..2]
        .iter()
        .map(|text| {
            text.lines()
                .find_map(|line| line.trim().parse::<u32>().ok())
        })
        .collect();
    assert!(pids[0].is_some() && pids[0] == pids[1], "{outputs:?}");
    let pid = pids[0].unwrap();
    assert!(
        outputs[2].contains(&format!("pid={pid}/{pid}")),
        "{outputs:?}"
    );
}

#[tokio::test]
async fn shell_files_bash_only_mode_uses_native_versions_and_turn_receipts() {
    for shell in ["brush", "bash"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (data, workspace) = (root.join("data"), root.join("ws"));
        fs::create_dir_all(workspace.join("sub")).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::write(workspace.join("sub/existing"), "first\n").unwrap();
        deepseek_code_core::modes::set_workspace_mode(&data, &workspace, "bash").unwrap();
        let calls = [
            "dc-write existing --content forbidden",
            "dc-read existing && dc-edit existing --old-string first --new-string second",
            "printf 'hello\\n' | dc-write new --stdin && apply_patch <<'PATCH'\n*** Begin Patch\n*** Add File: added\n+one\n*** End Patch\nPATCH",
            "dc-apply-patch <<'PATCH'\n*** Begin Patch\n*** Update File: added\n@@\n-one\n+two\n*** End Patch\nPATCH\nfalse",
        ].map(|command| ("Bash", json!({"shell":shell,"cwd":"sub","command":command})));
        let (mock, base, _server) = serve("openai", calls.to_vec()).await;
        let mut command = cli_command(&data, &workspace, &base, "openai", "bypass", "fixture");
        command.arg("-C").arg(&workspace);
        command.args(["--sandbox", "danger-full-access", "--", "Edit the files"]);
        finish(command).await;
        let requests = mock.requests.lock().unwrap();
        let last = requests.last().unwrap();
        let outputs = results(last);
        assert_eq!(outputs.len(), 4, "{shell}: {outputs:?}");
        for (path, bytes) in [
            ("existing", "second\n"),
            ("new", "hello\n"),
            ("added", "two\n"),
        ] {
            assert_eq!(
                fs::read_to_string(workspace.join("sub").join(path)).unwrap(),
                bytes,
                "{shell}: {outputs:?}"
            );
            assert!(!workspace.join(path).exists());
        }
        assert!(
            last["messages"].to_string().contains("Direct file writes"),
            "{shell}: {outputs:?}"
        );
    }
}

/// `dc-read` prints a reference to the media, which the request replaces.
#[tokio::test]
async fn dc_read_attaches_media_from_either_shell() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (data, workspace) = (root.join("data"), root.join("ws"));
    fs::create_dir_all(&workspace).unwrap();
    // One second of silence: 8 kHz, mono, 8 bits.
    let mut wav = b"RIFF\x64\x1f\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x40\x1f\0\0\x01\0\x08\0data\x40\x1f\0\0".to_vec();
    wav.resize(wav.len() + 8000, 128);
    fs::write(workspace.join("a.wav"), wav).unwrap();
    let calls = ["bash", "brush"].map(|shell| {
        (
            "Bash",
            json!({"shell":shell, "command":"dc-read a.wav; echo after"}),
        )
    });
    let (mock, base, _server) = serve("openai", calls.to_vec()).await;
    let mut command = cli_command(&data, &workspace, &base, "openai", "bypass", "fixture");
    command.arg("-C").arg(&workspace);
    command.args(["--sandbox", "danger-full-access", "--", "Listen"]);
    finish(command).await;
    let requests = mock.requests.lock().unwrap();
    let last = requests.last().unwrap();
    assert!(!last["messages"].to_string().contains("[[dc-media:"));
    let results = results(last);
    assert_eq!(results.len(), 2);
    for result in results {
        // The fixture model cannot hear, so it is told what the file is.
        assert!(result.contains("a.wav (audio/wav"), "{result}");
        assert!(result.contains("after"), "{result}");
    }
}
