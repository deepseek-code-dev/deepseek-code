use deepseek_code_core::tools::{execute_tool, execute_tool_async};
use serde_json::json;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const SESSION: &str = "00000000-0000-0000-0000-0000000000ab";

struct DataDirRestore(Option<OsString>);
impl Drop for DataDirRestore {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => std::env::set_var(deepseek_code_core::runtime::DATA_DIR_ENV, value),
            None => std::env::remove_var(deepseek_code_core::runtime::DATA_DIR_ENV),
        }
    }
}

fn node_available() -> bool {
    std::process::Command::new(if cfg!(windows) { "node.exe" } else { "node" })
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn real_node() -> Option<PathBuf> {
    let output = std::process::Command::new(if cfg!(windows) { "node.exe" } else { "node" })
        .args(["-p", "process.execPath"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn tool_get(root: &Path, task_id: &str) -> serde_json::Value {
    deepseek_code_core::tools::tasks::execute_for_session(
        "TaskGet",
        json!({"task_id": task_id, "block": false}),
        root,
        SESSION,
    )
    .unwrap()
}

async fn tool_get_blocking(root: &Path, task_id: &str) -> serde_json::Value {
    deepseek_code_core::tools::tasks::execute_for_session_async(
        "TaskGet",
        json!({"task_id": task_id, "block": true, "timeout": 15_000}),
        root,
        SESSION,
    )
    .await
    .unwrap()
}

/// The owner task drops the lifetime guard just after it records the terminal
/// status, so allow a moment before asserting that the ephemeral file is gone.
async fn wait_for_removal(path: &Path) {
    for _ in 0..200 {
        if !path.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!path.exists(), "{} was not removed", path.display());
}

#[tokio::test]
async fn node_tool_runs_files_env_saves_and_times_out() {
    if !node_available() {
        eprintln!("skipping Node integration checks: no node executable found");
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let _restore = DataDirRestore(std::env::var_os(deepseek_code_core::runtime::DATA_DIR_ENV));
    std::env::set_var(deepseek_code_core::runtime::DATA_DIR_ENV, data.path());
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().to_str().unwrap();

    // Normal stdout and stderr stay separate, and the shared result names Node.
    let output = execute_tool_async(
        "Node",
        json!({"code": "console.log('out'); console.error('err')"}),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["stdout"], "out\n", "{output}");
    assert_eq!(output["stderr"], "err\n", "{output}");
    assert_eq!(output["exit_code"], 0, "{output}");
    assert_eq!(output["shell"], "node", "{output}");
    assert_eq!(output["script_saved"], false, "{output}");
    assert!(output.get("script_path").is_none(), "{output}");
    assert_eq!(output["interpreter_source"], "PATH", "{output}");
    assert_eq!(output["interpreter_changed"], false, "{output}");
    assert!(output["interpreter"]
        .as_str()
        .is_some_and(|path| Path::new(path).is_absolute()));

    // Requested cwd and env are visible to the child; stdin is at EOF.
    let sub = workspace.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let output = execute_tool_async(
        "Node",
        json!({
            "code": "const fs=require('fs'); console.log(process.env.DCL_NODE_TEST); console.log(fs.readFileSync(0).length); console.log(process.cwd());",
            "cwd": "sub",
            "env": {"DCL_NODE_TEST": "visible"}
        }),
        cwd,
    )
    .await
    .unwrap();
    let stdout = output["stdout"].as_str().unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[0], "visible", "{stdout}");
    assert_eq!(lines[1], "0", "{stdout}");
    assert_eq!(
        PathBuf::from(lines[2]).canonicalize().unwrap(),
        sub.canonicalize().unwrap()
    );

    // Nonzero exits, including 141, are failures; empty output is still success.
    let output = execute_tool_async("Node", json!({"code": "process.exit(7)"}), cwd)
        .await
        .unwrap();
    assert_eq!(output["exit_code"], 7, "{output}");
    assert_eq!(output["success"], false, "{output}");
    let output = execute_tool_async("Node", json!({"code": "process.exit(141)"}), cwd)
        .await
        .unwrap();
    assert_eq!(output["exit_code"], 141, "{output}");
    assert_eq!(output["success"], false, "{output}");
    assert_eq!(output["pipeline_sigpipe"], false, "{output}");
    #[cfg(unix)]
    {
        let output = execute_tool_async(
            "Node",
            json!({"code": "process.kill(process.pid, 'SIGKILL')"}),
            cwd,
        )
        .await
        .unwrap();
        assert_eq!(output["signal"], 9, "{output}");
        assert!(output["exit_code"].is_null(), "{output}");
        assert_eq!(output["success"], false, "{output}");
    }
    let output = execute_tool_async("Node", json!({"code": "const value = 1;"}), cwd)
        .await
        .unwrap();
    assert_eq!(output["stdout"], "", "{output}");
    assert_eq!(output["success"], true, "{output}");

    // A saved .cjs file returns an absolute path and a repeat save overwrites it.
    let saved = execute_tool_async(
        "Node",
        json!({"code": "console.log('saved-one')", "save_name": "node/script/001.cjs"}),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(saved["script_saved"], true, "{saved}");
    let script = workspace.path().join("temp/node/script/001.cjs");
    assert_eq!(
        std::fs::read_to_string(&script).unwrap(),
        "console.log('saved-one')"
    );
    let path = saved["script_path"].as_str().unwrap();
    assert!(Path::new(path).is_absolute(), "{path}");
    assert_eq!(
        Path::new(path).canonicalize().unwrap(),
        script.canonicalize().unwrap()
    );
    execute_tool_async(
        "Node",
        json!({"code": "console.log('saved-two')", "save_name": "node/script/001.cjs"}),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&script).unwrap(),
        "console.log('saved-two')"
    );

    // A foreground timeout stops the process through the shared shell result.
    let output = execute_tool_async(
        "Node",
        json!({"code": "setInterval(() => {}, 1000)", "timeout": 100}),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["timed_out"], true, "{output}");
    assert_eq!(output["is_error"], true, "{output}");

    // Large output is bounded by the shared capture.
    let output = execute_tool_async(
        "Node",
        json!({"code": "console.log('x'.repeat(1200000))"}),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["stdout_truncated"], true, "{output}");
    assert!(
        output["stdout"].as_str().unwrap().len() < 1_200_000,
        "stdout should be bounded"
    );

    // The sync entry point runs the same tool.
    let output = execute_tool("Node", json!({"code": "console.log('sync')"}), cwd).unwrap();
    assert_eq!(output["stdout"], "sync\n");

    // An explicit invalid interpreter fails even though a default exists.
    let error = execute_tool_async(
        "Node",
        json!({"code": "console.log(1)", "interpreter": "/definitely/missing/node"}),
        cwd,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("/definitely/missing/node"), "{error}");
}

#[tokio::test]
async fn node_tool_file_package_and_module_semantics() {
    if !node_available() {
        eprintln!("skipping Node module checks: no node executable found");
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let _restore = DataDirRestore(std::env::var_os(deepseek_code_core::runtime::DATA_DIR_ENV));
    std::env::set_var(deepseek_code_core::runtime::DATA_DIR_ENV, data.path());
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().to_str().unwrap();

    std::fs::write(
        workspace.path().join("package.json"),
        r#"{"type":"module"}"#,
    )
    .unwrap();
    let package = |root: &Path, name: &str, main: &str, body: &str| {
        let directory = root.join("node_modules").join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("package.json"),
            format!(r#"{{"name":"{name}","version":"1.0.0","main":"{main}"}}"#),
        )
        .unwrap();
        std::fs::write(directory.join(main), body).unwrap();
    };
    package(
        workspace.path(),
        "root-pkg",
        "index.js",
        "module.exports = { value: 42 };",
    );
    package(
        &workspace.path().join("packages/app"),
        "sibling-pkg",
        "index.js",
        "module.exports = 7;",
    );
    let extras = workspace.path().join("extras");
    package(
        &extras,
        "extra-pkg",
        "index.js",
        "module.exports = 'extra';",
    );

    // A saved .mjs imports from the workspace and supports top-level await.
    let output = execute_tool_async(
        "Node",
        json!({
            "code": "import pkg from 'root-pkg';\nconsole.log(pkg.value);\nconsole.log(await Promise.resolve('tla'));",
            "save_name": "esm/entry.mjs",
            "cwd": "packages/app"
        }),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["stdout"], "42\ntla\n", "{output}");

    // ESM does not gain a cwd NODE_PATH entry; CJS does.
    let output = execute_tool_async(
        "Node",
        json!({
            "code": "try { await import('sibling-pkg'); console.log('resolved'); } catch (error) { console.log('esm-no-node-path'); }",
            "save_name": "esm/probe.mjs",
            "cwd": "packages/app"
        }),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["stdout"], "esm-no-node-path\n", "{output}");
    let output = execute_tool_async(
        "Node",
        json!({
            "code": "console.log(require('sibling-pkg'));",
            "save_name": "cjs/probe.cjs",
            "cwd": "packages/app"
        }),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["stdout"], "7\n", "{output}");

    // A saved .js follows its package scope: ESM under "type":"module",
    // CommonJS after the package changes.
    let output = execute_tool_async(
        "Node",
        json!({
            "code": "console.log(typeof require);\nconsole.log(await Promise.resolve('esm-js'));",
            "save_name": "scope/module.js"
        }),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["stdout"], "undefined\nesm-js\n", "{output}");
    std::fs::write(
        workspace.path().join("package.json"),
        r#"{"type":"commonjs"}"#,
    )
    .unwrap();
    let output = execute_tool_async(
        "Node",
        json!({
            "code": "console.log(typeof require);",
            "save_name": "scope/common.js"
        }),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["stdout"], "function\n", "{output}");

    // Relative requires resolve from the entry file's directory.
    let relative = workspace.path().join("temp/relative");
    std::fs::create_dir_all(&relative).unwrap();
    std::fs::write(
        relative.join("helper.cjs"),
        "module.exports = 'helper-value';",
    )
    .unwrap();
    let output = execute_tool_async(
        "Node",
        json!({
            "code": "console.log(require('./helper.cjs'));",
            "save_name": "relative/entry.cjs"
        }),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["stdout"], "helper-value\n", "{output}");

    // A requested NODE_PATH entry resolves for CommonJS.
    let output = execute_tool_async(
        "Node",
        json!({
            "code": "console.log(require('extra-pkg'));",
            "env": {"NODE_PATH": extras.join("node_modules").to_string_lossy()}
        }),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["stdout"], "extra\n", "{output}");

    // An ephemeral snippet stays CommonJS even when the workspace is a module.
    std::fs::write(
        workspace.path().join("package.json"),
        r#"{"type":"module"}"#,
    )
    .unwrap();
    let output = execute_tool_async(
        "Node",
        json!({"code": "console.log(typeof require, typeof __dirname);"}),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["stdout"], "function string\n", "{output}");
}

#[tokio::test]
async fn node_tool_save_paths_and_competing_writers() {
    if !node_available() {
        eprintln!("skipping Node save checks: no node executable found");
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let _restore = DataDirRestore(std::env::var_os(deepseek_code_core::runtime::DATA_DIR_ENV));
    std::env::set_var(deepseek_code_core::runtime::DATA_DIR_ENV, data.path());
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let cwd = workspace.path().to_str().unwrap();
    let outside_file = outside.path().join("outside.js");
    std::fs::write(&outside_file, "outside").unwrap();

    for name in [
        "../outside.js",
        "/absolute.js",
        "notes.txt",
        "1/2/3/4/5/6/7/8/9/x.js",
    ] {
        assert!(
            execute_tool_async(
                "Node",
                json!({"code": "console.log(1)", "save_name": name}),
                cwd,
            )
            .await
            .is_err(),
            "{name}"
        );
    }
    assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "outside");

    let directory_target = workspace.path().join("temp/dir.cjs");
    std::fs::create_dir_all(&directory_target).unwrap();
    let error = execute_tool_async(
        "Node",
        json!({"code": "console.log(1)", "save_name": "dir.cjs"}),
        cwd,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("not a regular file"), "{error}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&outside_file, workspace.path().join("temp/link.cjs")).unwrap();
        let error = execute_tool_async(
            "Node",
            json!({"code": "console.log(1)", "save_name": "link.cjs"}),
            cwd,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("symlink"), "{error}");
        assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "outside");

        symlink(outside.path(), workspace.path().join("temp/linkdir")).unwrap();
        let error = execute_tool_async(
            "Node",
            json!({"code": "console.log(1)", "save_name": "linkdir/escaped.cjs"}),
            cwd,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("symlink"), "{error}");
        assert!(!outside.path().join("escaped.cjs").exists());
    }

    // A managed run holds the save target: a competing writer gets a busy
    // result and the approved source stays in place.
    deepseek_code_core::config::OrchestrationConfig::init_global().unwrap();
    let first = deepseek_code_core::tools::background_shell::scope(
        Some((data.path().to_path_buf(), SESSION.to_owned())),
        execute_tool_async(
            "Node",
            json!({
                "code": "setTimeout(() => console.log('first-done'), 900)",
                "save_name": "busy.cjs",
                "run_in_background": true,
                "description": "Busy writer"
            }),
            cwd,
        ),
    )
    .await
    .unwrap();
    assert_eq!(first["status"], "running", "{first}");
    let target = workspace.path().join("temp/busy.cjs");
    let approved = std::fs::read_to_string(&target).unwrap();
    let error = execute_tool_async(
        "Node",
        json!({"code": "console.log('second')", "save_name": "busy.cjs"}),
        cwd,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("busy"), "{error}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), approved);

    let id = first["task_id"].as_str().unwrap().to_owned();
    let value = tool_get_blocking(data.path(), &id).await;
    assert_eq!(value["status"], "completed", "{value}");

    // Once the first run has finished, a later save may replace the file.
    let mut saved = None;
    for _ in 0..100 {
        match execute_tool_async(
            "Node",
            json!({"code": "console.log('second')", "save_name": "busy.cjs"}),
            cwd,
        )
        .await
        {
            Ok(value) => {
                saved = Some(value);
                break;
            }
            Err(error) if error.to_string().contains("busy") => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(error) => panic!("{error}"),
        }
    }
    let output = saved.expect("the completed run must release its save lock");
    assert_eq!(output["stdout"], "second\n", "{output}");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "console.log('second')"
    );
    assert!(target.exists(), "saved scripts persist");
}

#[tokio::test]
async fn node_tool_background_tasks_and_ephemeral_lifetime() {
    if !node_available() {
        eprintln!("skipping Node task checks: no node executable found");
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let _restore = DataDirRestore(std::env::var_os(deepseek_code_core::runtime::DATA_DIR_ENV));
    std::env::set_var(deepseek_code_core::runtime::DATA_DIR_ENV, data.path());
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().to_str().unwrap();
    deepseek_code_core::config::OrchestrationConfig::init_global().unwrap();

    // The ephemeral entry file stays alive until its background process ends.
    let result = deepseek_code_core::tools::background_shell::scope(
        Some((data.path().to_path_buf(), SESSION.to_owned())),
        execute_tool_async(
            "Node",
            json!({
                "code": "const fs=require('fs'); const file=__filename; console.log(file); console.log(fs.readFileSync(0).length); setTimeout(() => console.log(fs.readFileSync(file, 'utf8').includes('self-read-marker')), 400); // self-read-marker",
                "run_in_background": true,
                "description": "Lifetime probe",
                "env": {"DCL_NODE_SECRET": "hidden-env-value"}
            }),
            cwd,
        ),
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "running", "{result}");
    let id = result["task_id"].as_str().unwrap().to_owned();
    let snapshot = tool_get(data.path(), &id);
    let metadata = serde_json::to_string(&snapshot["metadata"]).unwrap();
    assert!(metadata.contains("Lifetime probe"), "{metadata}");
    assert!(!metadata.contains("self-read-marker"), "{metadata}");
    assert!(!metadata.contains("hidden-env-value"), "{metadata}");
    let value = tool_get_blocking(data.path(), &id).await;
    assert_eq!(value["status"], "completed", "{value}");
    let stdout = value["stdout"].as_str().unwrap_or_default();
    let mut lines = stdout.lines();
    let temporary = PathBuf::from(lines.next().unwrap());
    assert_eq!(
        temporary.file_name().unwrap().to_string_lossy(),
        "snippet.cjs"
    );
    assert_eq!(lines.next(), Some("0"), "background stdin: {stdout}");
    assert_eq!(lines.next(), Some("true"), "entry file: {stdout}");
    wait_for_removal(temporary.parent().unwrap()).await;

    // Cancellation is distinct from completion and removes the ephemeral file.
    let result = deepseek_code_core::tools::background_shell::scope(
        Some((data.path().to_path_buf(), SESSION.to_owned())),
        execute_tool_async(
            "Node",
            json!({
                "code": "require('fs').writeFileSync('started', __filename); setInterval(() => {}, 1000);",
                "run_in_background": true,
                "description": "Cancel probe"
            }),
            cwd,
        ),
    )
    .await
    .unwrap();
    let id = result["task_id"].as_str().unwrap().to_owned();
    let temporary = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(file) = std::fs::read_to_string(workspace.path().join("started")) {
                if Path::new(&file).is_file() {
                    break PathBuf::from(file);
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the task must have a live entry file before cancellation");
    let stopped = deepseek_code_core::tools::tasks::execute_for_session(
        "TaskStop",
        json!({"task_id": id}),
        data.path(),
        SESSION,
    )
    .unwrap();
    assert_eq!(stopped["cancellation_requested"], true, "{stopped}");
    let value = tool_get_blocking(data.path(), &id).await;
    assert_eq!(value["status"], "cancelled", "{value}");
    wait_for_removal(temporary.parent().unwrap()).await;

    // A foreground wait limit promotes the run and keeps its entry file.
    let result = deepseek_code_core::tools::background_shell::scope(
        Some((data.path().to_path_buf(), SESSION.to_owned())),
        execute_tool_async(
            "Node",
            json!({
                "code": "const fs=require('fs'); const file=__filename; console.log(file); setTimeout(() => { console.log(fs.readFileSync(0).length); console.log(fs.existsSync(file)); }, 700);",
                "timeout": 100
            }),
            cwd,
        ),
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "running", "{result}");
    assert_eq!(result["timed_out_to_background"], true, "{result}");
    let id = result["task_id"].as_str().unwrap().to_owned();
    let value = tool_get_blocking(data.path(), &id).await;
    assert_eq!(value["status"], "completed", "{value}");
    let stdout = value["stdout"].as_str().unwrap_or_default();
    let mut lines = stdout.lines();
    let temporary = PathBuf::from(lines.next().unwrap());
    assert_eq!(
        temporary.file_name().unwrap().to_string_lossy(),
        "snippet.cjs"
    );
    assert_eq!(lines.next(), Some("0"), "promoted stdin: {stdout}");
    assert_eq!(lines.next(), Some("true"), "{stdout}");
    wait_for_removal(temporary.parent().unwrap()).await;
}

#[cfg(unix)]
struct PathRestore(Option<OsString>);
#[cfg(unix)]
impl Drop for PathRestore {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => std::env::set_var("PATH", value),
            None => std::env::remove_var("PATH"),
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn node_tool_explicit_interpreter_and_activated_path() {
    if !node_available() {
        eprintln!("skipping Node interpreter checks: no node executable found");
        return;
    }
    let real = real_node().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let spaced = directory.path().join("node path");
    std::fs::create_dir_all(&spaced).unwrap();
    let wrapper = spaced.join("node");
    let quoted = real.display().to_string().replace('\'', "'\\''");
    std::fs::write(
        &wrapper,
        format!("#!/bin/sh\nDCL_NODE_WRAPPER=1 exec '{quoted}' \"$@\"\n"),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().to_str().unwrap();
    let code = "console.log(process.env.DCL_NODE_WRAPPER)";

    let output = execute_tool_async(
        "Node",
        json!({"code": code, "interpreter": wrapper.to_string_lossy()}),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(output["stdout"], "1\n", "{output}");
    assert_eq!(output["interpreter_source"], "parameter", "{output}");
    assert_eq!(
        output["interpreter_requested"],
        json!(wrapper.to_string_lossy()),
        "{output}"
    );
    assert_eq!(
        PathBuf::from(output["interpreter"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        wrapper.canonicalize().unwrap()
    );
    let reported = output["interpreter"].as_str().unwrap().to_owned();
    assert_eq!(
        output["interpreter_changed"],
        json!(
            reported
                != wrapper
                    .canonicalize()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
        ),
        "{output}"
    );

    let restore = PathRestore(std::env::var_os("PATH"));
    let mut paths = vec![spaced.clone()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let output = execute_tool_async("Node", json!({"code": code}), cwd)
        .await
        .unwrap();
    assert_eq!(output["stdout"], "1\n", "{output}");
    assert_eq!(output["interpreter_source"], "PATH", "{output}");
    assert_eq!(
        PathBuf::from(output["interpreter"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        wrapper.canonicalize().unwrap()
    );
    assert!(output.get("interpreter_requested").is_none(), "{output}");
    drop(restore);
}
