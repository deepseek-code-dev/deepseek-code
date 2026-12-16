//! Host writes and child writes have different enforcement points. Exercise both.
use deepseek_code_core::tools::{execute_tool_async, sandbox};
use serde_json::json;
use std::{fs, time::Duration};

#[tokio::test]
async fn node_policy_unusable_backend_preserves_saved_script() {
    // Isolate PATH and the backend cache from the real bubblewrap tests.
    const CHILD: &str = "DCL_TEST_NODE_FAILING_BACKEND";
    if std::env::var_os(CHILD).is_none() {
        let bin = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/bin/false", bin.path().join("bwrap")).unwrap();
        let paths = std::env::var_os("PATH").unwrap();
        let paths = std::iter::once(bin.path().to_owned()).chain(std::env::split_paths(&paths));
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "node::node_policy_unusable_backend_preserves_saved_script",
            ])
            .env(CHILD, "1")
            .env("PATH", std::env::join_paths(paths).unwrap())
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && output.contains("1 passed"),
            "{output}"
        );
        return;
    }
    super::init_bridge();
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let target = work.path().join("temp/saved.cjs");
    fs::create_dir(target.parent().unwrap()).unwrap();
    fs::write(&target, "old").unwrap();
    let policy = sandbox::policy(
        &json!({"mode":"workspace-write"}),
        work.path(),
        data.path(),
        &[],
    )
    .unwrap();
    let input = json!({"code":"console.log(42)","save_name":"saved.cjs","__sandbox":policy});
    let error = execute_tool_async("Node", input, work.path().to_str().unwrap())
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("sandbox could not start"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(target).unwrap(), "old");
}

#[tokio::test]
async fn node_policy_sandbox_files_and_proxy_questions() {
    if !sandbox::backend_usable() {
        eprintln!("skipping native Node sandbox test: bubblewrap unavailable");
        return;
    }
    super::init_bridge();
    // The system temp directory remains writable in both modes.
    let root = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
    let workspace = root.path().join("project");
    fs::create_dir(&workspace).unwrap();
    let cwd = workspace.to_str().unwrap();
    let data = tempfile::tempdir().unwrap();
    let settings = json!({"mode":"workspace-write","network":{"allowedDomains":[]}});
    let policy = sandbox::policy(&settings, &workspace, data.path(), &[]).unwrap();
    let (_guard, mut questions) = sandbox::register_asker(&policy).unwrap();
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    let app = axum::Router::new().route("/", axum::routing::get(|| async { "approved" }));
    let handle = tokio::spawn(async move { axum::serve(server, app).await.unwrap() });
    let code = r#"
        const fs = require('node:fs');
        fs.writeFileSync('inside', 'ok');
        try { fs.writeFileSync('../outside', 'no'); }
        catch (e) { console.log(e.code); }
        const proxy = new URL(process.env.HTTP_PROXY);
        require('node:http').get({hostname:proxy.hostname, port:proxy.port, path:process.env.TARGET},
            res => res.pipe(process.stdout));
    "#;
    for approve in [false, true] {
        let input = json!({"code":code, "__sandbox":policy, "timeout":15000,
            "env":{"HTTP_PROXY":"http://invalid.invalid", "TARGET":url}});
        let (result, ()) = tokio::join!(execute_tool_async("Node", input, cwd), async {
            let (target, reply) = tokio::time::timeout(Duration::from_secs(12), questions.recv())
                .await
                .expect("no sandbox host question")
                .unwrap();
            assert!(target.contains("127.0.0.1"), "{target}");
            reply.send(approve).unwrap();
        });
        let result = result.unwrap();
        assert_eq!(result["exit_code"], 0, "{result}");
        if approve {
            assert!(result.get("sandbox_network").is_none(), "{result}");
        } else {
            assert!(
                result["sandbox_network"]
                    .as_str()
                    .unwrap()
                    .contains("127.0.0.1"),
                "{result}"
            );
        }
        let output = result["stdout"].as_str().unwrap();
        assert!(
            output.contains("EROFS") || output.contains("EACCES"),
            "{output}"
        );
        assert!(
            output.contains(if approve {
                "approved"
            } else {
                "blocked by the sandbox"
            }),
            "{output}"
        );
        assert_eq!(fs::read_to_string(workspace.join("inside")).unwrap(), "ok");
        assert!(!root.path().join("outside").exists());
    }
    handle.abort();
    let readonly =
        sandbox::policy(&json!({"mode":"read-only"}), &workspace, data.path(), &[]).unwrap();
    let mut input = json!({"code":"console.log('temporary')", "__sandbox":readonly});
    let result = execute_tool_async("Node", input.clone(), cwd)
        .await
        .unwrap();
    assert_eq!(result["stdout"], "temporary\n", "{result}");
    input["save_name"] = json!("denied.cjs");
    let error = execute_tool_async("Node", input, cwd).await.unwrap_err();
    assert!(error.to_string().contains("read-only"), "{error}");
    assert!(!workspace.join("temp/denied.cjs").exists());
}
