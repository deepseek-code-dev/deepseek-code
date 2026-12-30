//! File memories through actual CLI requests and tools, both supported protocols.
#[cfg(target_os = "linux")]
#[path = "remote_development.rs"]
mod remote_development;
#[cfg(unix)]
#[path = "removed_add_dir.rs"]
mod removed_add_dir;
#[cfg(unix)]
#[path = "shell_read_scope.rs"]
mod shell_read_scope;
#[path = "removed_workspace.rs"]
mod removed_workspace;
#[cfg(unix)]
#[path = "system_shell_commands.rs"]
mod system_shell_commands;
#[path = "../support/tool_loading.rs"]
mod tool_loading;
use axum::{extract::State, routing::post, Json, Router};
use deepseek_code_core::{
    runtime::RuntimePaths,
    services::{memory_files::FileMemory, EnvironmentCredentials, ServiceContext},
};
use serde_json::{json, Value};
use std::{
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
struct Mock {
    protocol: &'static str,
    calls: Vec<(&'static str, Value)>,
    requests: Mutex<Vec<Value>>,
}
struct Server(tokio::task::JoinHandle<()>);
impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[test]
fn listing_an_authored_index_without_topics_preserves_all_39_bytes() {
    use std::{fs, path::Path, process::Command};
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("ws");
    let data = root.path().join("data");
    fs::create_dir(&workspace).unwrap();
    let paths = RuntimePaths::new(data.clone()).unwrap();
    let context = ServiceContext::open(paths, Arc::new(EnvironmentCredentials)).unwrap();
    let project = FileMemory::workspace(&context, &workspace).unwrap();
    let files = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_dcl"))
            .arg("--data-dir")
            .arg(&data)
            .arg("-C")
            .arg(&workspace)
            .args(["memory", "files"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let empty = files(&["list"]);
    assert_eq!(empty["scope"], project.scope.key());
    let dir = Path::new(empty["directory"].as_str().unwrap());
    assert!(!dir.exists());
    fs::create_dir_all(dir).unwrap();
    let index = dir.join("MEMORY.md");
    let authored = b"Use the reviewed deployment checklist.\n";
    assert_eq!(authored.len(), 39);
    fs::write(&index, authored).unwrap();
    let listed = files(&["list"]);
    assert_eq!(fs::read(&index).unwrap(), authored);
    assert_eq!(listed["index"], std::str::from_utf8(authored).unwrap());
    assert_eq!(listed["generation"], 0);
    assert!(!data.join("data/memory/state").exists());

    fs::write(dir.join("topic.md"), note("Topic", "body")).unwrap();
    let preview = files(&["repair"]);
    assert_eq!(preview["before"], listed["index"]);
    assert!(preview["after"]
        .as_str()
        .unwrap()
        .contains("[Topic](topic.md)"));
    assert_eq!(fs::read(&index).unwrap(), authored);
    assert!(!data.join("data/memory/state").exists());
    let applied = files(&[
        "repair",
        "--confirm",
        preview["confirmation"].as_str().unwrap(),
    ]);
    assert_eq!(applied["applied"], true);
    assert_eq!(
        fs::read_to_string(index).unwrap(),
        preview["after"].as_str().unwrap()
    );
}
#[test]
fn startup_indexes_before_input_follow_scope_switches_and_skip_observers() {
    use deepseek_code_core::services::{memory_files, session_messages::ExecutionLease};
    use std::{fs, process::Command};
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("ws");
    fs::create_dir(&workspace).unwrap();
    let paths = RuntimePaths::new(temp.path().join("data")).unwrap();
    let context = ServiceContext::open(paths.clone(), Arc::new(EnvironmentCredentials)).unwrap();
    let project = FileMemory::workspace(&context, &workspace).unwrap().directory;
    let id = uuid::Uuid::new_v4().to_string();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_dcl"))
            .current_dir(&workspace)
            .arg("--data-dir").arg(&paths.data_dir)
            .arg("--init-only").args(args).stdin(Stdio::null()).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    let mut config = memory_files::config(&context).unwrap();
    config.session_enabled = false;
    memory_files::save_config(&context, &config).unwrap();
    run(&["--session-id", &id]);
    let shard = context.db.open_session(&id).unwrap();
    let session = shard.memory_directory();
    assert_eq!(fs::read(project.join("MEMORY.md")).unwrap(), b"");
    assert!(!session.exists());
    fs::remove_file(project.join("MEMORY.md")).unwrap();
    config.project_enabled = false;
    config.session_enabled = true;
    memory_files::save_config(&context, &config).unwrap();
    run(&["--resume", &id, "--permission-mode", "plan"]);
    assert!(!session.exists());
    let lease = ExecutionLease::acquire(&paths.data_dir, shard.incarnation()).unwrap().unwrap();
    run(&["--resume", &id]);
    assert!(!session.exists());
    drop(lease);
    run(&["--resume", &id]);
    assert!(!project.join("MEMORY.md").exists());
    assert_eq!(fs::read(session.join("MEMORY.md")).unwrap(), b"");
    config.project_enabled = true;
    memory_files::save_config(&context, &config).unwrap();
    for dir in [&session, &project] {
        fs::write(dir.join("MEMORY.md"), b"authored\r\n").unwrap();
        fs::write(dir.join("topic.md"), b"keep").unwrap();
    }
    run(&["--resume", &id]);
    for dir in [&session, &project] {
        assert_eq!(fs::read(dir.join("MEMORY.md")).unwrap(), b"authored\r\n");
        assert_eq!(fs::read(dir.join("topic.md")).unwrap(), b"keep");
    }
}

async fn respond(
    State(mock): State<Arc<Mock>>,
    Json(body): Json<Value>,
) -> impl axum::response::IntoResponse {
    let step = {
        let mut requests = mock.requests.lock().unwrap();
        let step = requests.len();
        requests.push(body);
        step
    };
    let call = mock.calls.get(step);
    let id = format!("memory-call-{step}");
    let events = if mock.protocol == "openai" {
        vec![
            json!({"choices":[{"index":0,"delta":match call {Some((name,input))=>json!({"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":input.to_string()}}]}),None=>json!({"content":"verified"})},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":if call.is_some(){"tool_calls"}else{"stop"}}]}),
        ]
    } else {
        let mut events = vec![
            json!({"type":"message_start","message":{"id":"msg-memory","type":"message","role":"assistant","model":"fixture","content":[],"usage":{"input_tokens":10,"output_tokens":0}}}),
        ];
        if let Some((name, input)) = call {
            events.push(json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}));
            events.push(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":input.to_string()}}));
        } else {
            events.push(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}));
            events.push(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"verified"}}));
        }
        events.extend([json!({"type":"content_block_stop","index":0}),json!({"type":"message_delta","delta":{"stop_reason":if call.is_some(){"tool_use"}else{"end_turn"}},"usage":{"output_tokens":10}}),json!({"type":"message_stop"})]);
        events
    };
    let mut stream = events
        .into_iter()
        .map(|e| format!("data: {e}\n\n"))
        .collect::<String>();
    if mock.protocol == "openai" {
        stream.push_str("data: [DONE]\n\n");
    }
    ([("content-type", "text/event-stream")], stream)
}
fn note(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: 中文测试 fixture preferences\nmetadata:\n  type: user\n---\n{body}\n")
}
fn cli_command(
    root: &std::path::Path,
    workspace: &std::path::Path,
    base: &str,
    protocol: &str,
    mode: &str,
    model: &str,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"));
    command
        .current_dir(workspace)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .args([
            "--data-dir",
            root.to_str().unwrap(),
            "--base-url",
            base,
            "--api-format",
            protocol,
            "--api-key-env",
            "MEMORY_FILES_FIXTURE_KEY",
            "--model",
            model,
            "--print",
            "--output-format",
            "stream-json",
            "--permission-mode",
            mode,
        ])
        .env("MEMORY_FILES_FIXTURE_KEY", "local-only")
        .env("NO_PROXY", "127.0.0.1");
    for (key, _) in std::env::vars() {
        if key.starts_with("DEEPSEEK_CODE") {
            command.env_remove(key);
        }
    }
    command
}
async fn run(
    root: &std::path::Path,
    workspace: &std::path::Path,
    base: &str,
    protocol: &str,
    mode: &str,
    resume: Option<&str>,
    generated: bool,
) -> std::process::Output {
    let mut command = cli_command(root, workspace, base, protocol, mode, "fixture");
    if let Some(id) = resume {
        command.args(["--resume", id]);
    }
    if generated {
        command.args([
            "--generated-continuation=resume",
            "--",
            "Continue toward the goal: 中文测试 fixture preferences",
        ]);
    } else {
        command.args([
            "--",
            "<system-reminder>中文测试 fixture preferences</system-reminder>",
        ]);
    }
    finish(command).await
}
async fn finish(mut command: tokio::process::Command) -> std::process::Output {
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .expect("CLI timeout")
        .unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}
// The stable environment precedes the greeting; memory accompanies the first task.
fn initial_users(request: &Value) -> [String; 2] {
    let mut users = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user");
    std::array::from_fn(|_| match &users.next().unwrap()["content"] {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => panic!("unexpected user content: {other}"),
    })
}

async fn scenario(protocol: &'static str, plan: bool) {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("project");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("AGENTS.md"), "project-layout-marker").unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    let context = ServiceContext::open(paths.clone(), Arc::new(EnvironmentCredentials)).unwrap();
    let memory = FileMemory::workspace(&context, &workspace).unwrap();
    memory
        .put(
            "preferences.md",
            &note("中文 preferences", "unique-body-recall-marker"),
            None,
        )
        .unwrap();
    let global = paths.data_dir.join("data/memory/global");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(global.join("MEMORY.md"), "global-index-row\n").unwrap();
    const PROJECT_ROW: &str = "- [中文 preferences](preferences.md)";
    std::fs::write(
        memory.directory.join("MEMORY.md"),
        format!("{PROJECT_ROW}\n"),
    )
    .unwrap();
    let legacy = deepseek_code_core::memory::MemExClient::with_path(
        paths.data_dir.join("data/memory.sqlite3"),
    );
    legacy
        .ingest(
            "中文测试 legacy-unassigned-must-not-recall",
            Some(0.9),
            None,
        )
        .await
        .unwrap();
    tool_loading::enable(&paths.data_dir, &["ApplyPatch"]);
    let file = memory.directory.join("preferences.md");
    let second = memory.directory.join("second.md");
    let mut calls = vec![
        ("Read", json!({"file_path":file})),
        (
            "Edit",
            json!({"file_path":file,"old_string":"unique-body-recall-marker","new_string":"updated-body-marker"}),
        ),
    ];
    if !plan {
        calls.extend([
        ("Write",json!({"file_path":second,"content":note("Temporary","created-by-model")})),
        ("Read",json!({"file_path":second})),
        ("ApplyPatch",json!({"patch":format!("*** Begin Patch\n*** Delete File: {}\n*** End Patch",second.display())})),
        ("Write",json!({"file_path":workspace.join("outside.txt"),"content":"must ask, denied in dontAsk"})),
    ]);
    }
    let expected_requests = calls.len() + 1;
    let (mock, base, _server) = serve(protocol, calls).await;
    run(
        &paths.data_dir,
        &workspace,
        &base,
        protocol,
        if plan { "plan" } else { "dontAsk" },
        None,
        false,
    )
    .await;
    {
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), expected_requests, "{requests:#?}");
        for request in requests.iter() {
            let system = if protocol == "anthropic" {
                request["system"].to_string()
            } else {
                request["messages"][0]["content"].to_string()
            };
            let users = initial_users(request);
            let [fixed, first] = &users;
            assert!(
                !system.contains("<project_memory>")
                    && !system.contains("unique-body-recall-marker")
            );
            assert_eq!(system.matches("project-layout-marker").count(), 1);
            assert!(fixed.contains("The current date and time is"));
            assert!(!fixed.contains("<global_memory>") && !fixed.contains("<project_memory>"));
            assert!(!fixed.contains("<deploy_memory_location>"));
            assert!(users.iter().all(|s| !s.contains("project-layout-marker")));
            let global = first.find("<global_memory>").unwrap();
            let index = first.find("<project_memory>").unwrap();
            let deploy = first.find("<deploy_memory_location>").unwrap();
            assert!(global < index && index < deploy);
            assert!(first[global..index].contains("global-index-row"));
            assert!(first[index..deploy].contains(PROJECT_ROW));
            assert!(!first.contains("<session_memory>"));
            assert_eq!(first.matches("Relevant project memory files:").count(), 0);
            assert_eq!(
                users,
                initial_users(&requests[0]),
                "a tool round changed the initial context or task"
            );
            for message in request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .skip_while(|m| m["role"] != "user")
                .skip(1)
            {
                if message["role"] != "assistant" {
                    assert!(!message["content"]
                        .to_string()
                        .contains("Relevant project memory files:"));
                }
            }
            assert!(!request["tools"].to_string().contains("memory_search"));
            assert!(!request["tools"].to_string().contains("memory_ingest"));
            assert!(!request["messages"]
                .to_string()
                .contains("legacy-unassigned-must-not-recall"));
        }
        assert!(!requests[0]["messages"]
            .to_string()
            .contains("unique-body-recall-marker"));
        let last = requests.last().unwrap().to_string();
        assert!(
            last.contains(if plan { "Plan mode" } else { "Deleted memory" }),
            "{last}"
        );
        if !plan {
            assert!(last.contains("Saved memory"), "{last}");
        }
    }
    assert!(!workspace.join("outside.txt").exists());
    assert!(!second.exists());
    let saved = memory
        .store(false)
        .unwrap()
        .read("preferences.md")
        .unwrap()
        .unwrap();
    assert!(saved.document.body.contains(if plan {
        "unique-body-recall-marker"
    } else {
        "updated-body-marker"
    }));
    std::fs::write(
        memory.directory.join("MEMORY.md"),
        format!(
            "{PROJECT_ROW}\nmanual-index-edit-on-resume\n{}hidden-tail",
            "x".repeat(8 * 1024 * 1024)
        ),
    )
    .unwrap();
    let id = context.db.latest_code(&workspace).unwrap().unwrap().id;
    run(
        &paths.data_dir,
        &workspace,
        &base,
        protocol,
        if plan { "plan" } else { "dontAsk" },
        Some(&id),
        true,
    )
    .await;
    {
        let requests = mock.requests.lock().unwrap();
        let generated = requests.last().unwrap()["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        let content = generated["content"].to_string();
        assert!(content.contains("Continue toward the goal"));
        assert!(!content.contains("Relevant project memory files:"));
        assert!(content.contains("manual-index-edit-on-resume"));
        assert!(!content.contains(PROJECT_ROW));
        assert!(!content.contains("global-index-row"));
    }
    run(
        &paths.data_dir,
        &workspace,
        &base,
        protocol,
        if plan { "plan" } else { "dontAsk" },
        Some(&id),
        false,
    )
    .await;
    let requests = mock.requests.lock().unwrap();
    let last = requests.last().unwrap();
    assert_eq!(initial_users(last), initial_users(&requests[0]));
    assert!(!initial_users(last)[1].contains("manual-index-edit-on-resume"));
    let text = last["messages"].to_string();
    assert_eq!(text.matches("manual-index-edit-on-resume").count(), 1);
    assert!(text.contains("[MEMORY.md truncated") && !text.contains("hidden-tail"));
    assert!(!text.contains("Relevant project memory files:"));
    drop(requests);
    assert_eq!(legacy.stats().await.unwrap().total_memories, 1);
}
#[tokio::test]
async fn gpt_updates_empty_profile_with_apply_patch() {
    const MODEL: &str = "gpt-5";
    const PREFERENCE: &str = "- 回答时不要使用表格。";
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("project");
    std::fs::create_dir(&workspace).unwrap();
    let data = root.path().join("data");
    let profile = data.join("memory/profile/MEMORY.md");
    let read = ("Read", json!({"file_path":profile}));
    let patch = format!(
        "*** Begin Patch\n*** Update File: {}\n@@\n+{PREFERENCE}\n*** End Patch",
        profile.display()
    );
    let (mock, base, _server) = serve(
        "openai",
        vec![read.clone(), ("ApplyPatch", json!({"patch":patch})), read],
    )
    .await;
    let mut command = cli_command(&data, &workspace, &base, "openai", "dontAsk", MODEL);
    command.args(["--", "请记住：回答时不要使用表格。"]);
    finish(command).await;

    let requests = mock.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0]["model"], MODEL);
    for request in requests.iter() {
        let system = request["messages"][0]["content"].as_str().unwrap();
        assert!(
            system.contains("ApplyPatch (Add File)") && system.contains("ApplyPatch (Update File)")
        );
        let words = system.split(|c: char| !c.is_alphanumeric());
        assert!(!words.clone().any(|w| matches!(w, "Edit" | "Write")));
        assert!(system.contains("Update the supplied path in a single-file operation"));
    }
    let names: Vec<_> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Read") && names.contains(&"ApplyPatch"));
    assert!(!["Edit", "Write", "MultiEdit"]
        .iter()
        .any(|name| names.contains(name)));
    let result = |step| tool_result(&requests, step);
    let empty_version = deepseek_code_core::memory::files::content_hash(b"");
    assert!(result(0).contains(&empty_version), "{}", result(0));
    let patched = result(1);
    assert!(
        !patched.starts_with("Error:") && patched.contains("MEMORY.md"),
        "{patched}"
    );
    assert!(result(2).contains(PREFERENCE), "{}", result(2));
    assert_eq!(
        std::fs::read_to_string(profile).unwrap(),
        format!("{PREFERENCE}\n")
    );
}

fn tool_result(requests: &[Value], step: usize) -> &str {
    let id = format!("memory-call-{step}");
    requests[step + 1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == id)
        .unwrap()["content"]
        .as_str()
        .unwrap()
}

#[tokio::test]
async fn gpt_adds_and_updates_session_memory_with_only_apply_patch() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("project");
    std::fs::create_dir(&workspace).unwrap();
    let data = root.path().join("data");
    let id = uuid::Uuid::new_v4().to_string();
    let dir = data.join("data/sessions").join(&id).join("memory");
    let file = dir.join("progress.md");
    let index = dir.join("MEMORY.md");
    let read = ("Read", json!({"file_path":file}));
    let add = format!(
        "*** Begin Patch\n*** Add File: {}\n+---\n+name: Progress\n+description: Session checkpoint\n+metadata:\n+  type: reference\n+---\n+first fact\n*** End Patch",
        file.display()
    );
    let update = format!(
        "*** Begin Patch\n*** Update File: {}\n@@\n-first fact\n+second fact\n*** End Patch",
        file.display()
    );
    let (mock, base, _server) = serve(
        "openai",
        vec![
            ("Read", json!({"file_path":index})),
            ("ApplyPatch", json!({"patch":add})),
            read.clone(),
            ("ApplyPatch", json!({"patch":update})),
            read,
        ],
    )
    .await;
    let mut command = cli_command(
        &data,
        &workspace,
        &base,
        "openai",
        "dontAsk",
        "gpt-6.3-astra",
    );
    command.args(["--session-id", &id, "--", "Save progress in this session."]);
    finish(command).await;

    let requests = mock.requests.lock().unwrap();
    assert_eq!(requests.len(), 6);
    let first = &requests[0];
    let tools = first["tools"].as_array().unwrap();
    let has = |name: &str| tools.iter().any(|t| t["function"]["name"] == name);
    assert!(has("ApplyPatch") && has("Read"));
    assert!(!has("Edit") && !has("Write") && !has("MultiEdit"));
    let prompt = initial_users(first).join("\n").replace('\\', "/");
    assert!(prompt.contains("<session_memory_location>"));
    assert!(prompt.contains(&index.to_string_lossy().replace('\\', "/")));
    assert!(first["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("single-entry patch"));
    for step in [1, 3] {
        let result = tool_result(&requests, step);
        assert!(
            result.contains("Saved memory progress.md.") && !result.contains("file_change"),
            "{result}"
        );
    }
    assert!(tool_result(&requests, 2).contains("first fact"));
    assert!(tool_result(&requests, 4).contains("second fact"));
    assert!(std::fs::read_to_string(file)
        .unwrap()
        .ends_with("second fact\n"));
    let rows = std::fs::read_to_string(index).unwrap();
    assert_eq!(rows.matches("[Progress](progress.md)").count(), 1);
}

#[tokio::test]
async fn gpt_deployment_record_acknowledges_only_a_successful_managed_save() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let file = data.join("data/memory/deploy/fixture.md");
    let patch = format!(
        "*** Begin Patch\n*** Add File: {}\n+---\n+name: Fixture\n+description: Local fixture\n+metadata:\n+  type: reference\n+---\n+Saved endpoint\n*** End Patch",
        file.display()
    );
    let (mock, base, _server) = serve(
        "openai",
        vec![
            ("Read", json!({"file_path":file.with_file_name("MEMORY.md")})),
            (
                "Bash",
                json!({"command":"true || ssh fixture 'opkg install fixture'"}),
            ),
            ("ApplyPatch", json!({"patch":patch})),
        ],
    )
    .await;
    let mut command = cli_command(&data, root.path(), &base, "openai", "bypass", "gpt-5");
    command.args(["--", "Save the deployment record."]);
    finish(command).await;
    let requests = mock.requests.lock().unwrap();
    assert!(std::fs::read_to_string(file)
        .unwrap()
        .contains("Saved endpoint"));
    assert_eq!(requests.len(), 4, "no extra request after the answer");
    assert!(!requests[3]
        .to_string()
        .contains("no deployment record was updated"));
}

#[tokio::test]
async fn toolscript_saved_output_survives_resume_but_not_a_session_change() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let ws = root.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    std::fs::create_dir_all(data.join("config")).unwrap();
    std::fs::write(
        data.join("config/settings.json"),
        json!({"permissions":{"allow":["ToolScript","Read"]}}).to_string(),
    )
    .unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let make = r#"return JSON.stringify({instructions: '段落 '.repeat(3500) + 'middle-marker' + ' line'.repeat(3500)})"#;
    let (mock, base, _server) = serve("openai", vec![("ToolScript", json!({"source":make}))]).await;
    let mut command = cli_command(&data, &ws, &base, "openai", "dontAsk", "gpt-5");
    command.args(["--session-id", &id, "--", "Produce a long JSON result"]);
    finish(command).await;
    let path = {
        let requests = mock.requests.lock().unwrap();
        let preview = tool_result(&requests, 0);
        assert!(!preview.contains("middle-marker"));
        preview
            .lines()
            .find_map(|line| line.strip_prefix("Saved tool result (")?.split_once("): "))
            .expect("saved result path")
            .1
            .to_owned()
    };
    let source = r#"
        try { fs.readFileSync(args.path); return 'fs escaped'; }
        catch (e) { if (!e.message.includes('tools.read_output')) throw e; }
        try {
            const text = await tools.read_output(args.path);
            return JSON.parse(text).instructions.includes('middle-marker') ? 'recovered-json' : 'incomplete';
        } catch (e) {
            if (e.message.includes('Not a saved tool result from this session')) return 'session-denied';
            throw e;
        }
    "#;
    for (resume, expected) in [(true, "recovered-json"), (false, "session-denied")] {
        let (reader, base, _server) = serve(
            "openai",
            vec![("ToolScript", json!({"source":source,"args":{"path":path}}))],
        )
        .await;
        let mut command = cli_command(&data, &ws, &base, "openai", "dontAsk", "gpt-5");
        if resume {
            command.args(["--resume", &id]);
        }
        command.args(["--", "Check the saved JSON result"]);
        finish(command).await;
        let requests = reader.requests.lock().unwrap();
        let result = requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|m| m["role"] == "tool")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(result.contains(expected), "{result}");
    }
}

#[tokio::test]
async fn toolscript_deploy_memory_uses_owner_not_fs() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let ws = root.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    let path = data.join("data/memory/deploy/fixture.md");
    std::fs::create_dir_all(data.join("config")).unwrap();
    std::fs::write(data.join("config/settings.json"),
        json!({"permissions":{"allow":["ToolScript"]}}).to_string()).unwrap();
    let patch = format!("*** Begin Patch\n*** Add File: {}\n+---\n+name: Fixture\n+description: Test endpoint\n+metadata:\n+  type: reference\n+---\n+saved-fixture\n*** End Patch", path.display());
    let source = r#"
        await tools.apply_patch(args.patch);
        let denied = false;
        try { fs.readFileSync(args.path); } catch (e) { denied = e.message.includes('tools.read') && e.message.includes('tools.apply_patch'); }
        const r = await tools.read(args.path);
        return denied && r.content.includes('saved-fixture') ? 'owner-read-ok' : 'failed';
    "#;
    let (mock, base, _server) = serve("openai", vec![("ToolScript", json!({"source":source,"args":{"path":path,"patch":patch}}))]).await;
    let mut command = cli_command(&data, &ws, &base, "openai", "dontAsk", "gpt-5");
    command.args(["--", "Save a test record"]);
    finish(command).await;
    let requests = mock.requests.lock().unwrap();
    let result = tool_result(&requests, 0);
    assert!(result.contains("owner-read-ok"), "{result}");
}

#[tokio::test]
async fn gpt_deployment_memory_is_shared_across_projects_only_on_explicit_read() {
    use std::fs;

    const ROW: &str = "[Canary registry](canary.md)";
    const ORIGINAL: &str = "registry-one.invalid";
    const UPDATED: &str = "registry-two.invalid";
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let first = root.path().join("first");
    let second = root.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let deploy = data.join("data/memory/deploy");
    let index = deploy.join("MEMORY.md");
    let file = deploy.join("canary.md");
    let read_index = ("Read", json!({"file_path":index}));
    let read_file = ("Read", json!({"file_path":file}));
    let add = format!(
        "*** Begin Patch\n*** Add File: {}\n+---\n+name: Canary registry\n+description: Canary deployment endpoint\n+metadata:\n+  type: reference\n+---\n+{ORIGINAL}\n*** End Patch",
        file.display()
    );
    let update = format!(
        "*** Begin Patch\n*** Update File: {}\n@@\n-{ORIGINAL}\n+{UPDATED}\n*** End Patch",
        file.display()
    );
    let (writer, base, _writer_server) = serve(
        "openai",
        vec![
            read_index.clone(),
            ("ApplyPatch", json!({"patch":add})),
            read_file.clone(),
            ("ApplyPatch", json!({"patch":update})),
        ],
    )
    .await;
    let mut command = cli_command(&data, &first, &base, "openai", "dontAsk", "gpt-5");
    command.args(["--", "Save and update the canary deployment endpoint."]);
    finish(command).await;
    {
        let requests = writer.requests.lock().unwrap();
        assert_eq!(requests.len(), 5);
        let empty = deepseek_code_core::memory::files::content_hash(b"");
        assert!(tool_result(&requests, 0).contains(&empty));
        assert!(tool_result(&requests, 2).contains(ORIGINAL));
    }
    assert!(fs::read_to_string(&index).unwrap().contains(ROW));
    assert!(fs::read_to_string(&file).unwrap().contains(UPDATED));

    let (reader, base, _reader_server) = serve("openai", vec![read_index, read_file]).await;
    let query = || {
        let mut command = cli_command(&data, &second, &base, "openai", "dontAsk", "gpt-5");
        command.args(["--", "What is the canary deployment endpoint?"]);
        finish(command)
    };
    query().await;
    let index_path = index.to_string_lossy().replace('\\', "/");
    let has_location = |request: &Value| {
        let [fixed, task] = initial_users(request);
        assert!(!fixed.contains("<deploy_memory_location>"));
        task.contains("<deploy_memory_location>") && task.replace('\\', "/").contains(&index_path)
    };
    {
        let requests = reader.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        let system = requests[0]["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("Deployment memory"));
        assert!(system.replace('\\', "/").contains("data/memory/deploy"));
        assert!(has_location(&requests[0]));
        let initial = requests[0].to_string();
        assert!(!initial.contains("canary.md") && !initial.contains(UPDATED));
        assert!(tool_result(&requests, 0).contains(ROW));
        assert!(!requests[1].to_string().contains(UPDATED));
        assert!(tool_result(&requests, 1).contains(UPDATED));
    }

    let mut disable = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"));
    disable
        .current_dir(&second)
        .arg("--data-dir")
        .arg(&data)
        .args(["config", "set", "memory.deploy_enabled", "false"]);
    finish(disable).await;
    query().await;
    let requests = reader.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let system = requests[3]["messages"][0]["content"].as_str().unwrap();
    assert!(!system.contains("Deployment memory"));
    assert!(!system.replace('\\', "/").contains("data/memory/deploy"));
    assert!(!has_location(&requests[3]));
    assert!(fs::read_to_string(file).unwrap().contains(UPDATED));
}

#[tokio::test]
async fn file_memory_cli_openai_index_tools_and_resume() {
    scenario("openai", false).await;
}
#[tokio::test]
async fn file_memory_cli_anthropic_index_tools_and_resume() {
    scenario("anthropic", false).await;
}
#[tokio::test]
async fn file_memory_cli_plan_reads_but_cannot_edit() {
    scenario("openai", true).await;
}

async fn serve(
    protocol: &'static str,
    calls: Vec<(&'static str, Value)>,
) -> (Arc<Mock>, String, Server) {
    let mock = Arc::new(Mock {
        protocol,
        calls,
        requests: Mutex::new(vec![]),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(respond))
        .route("/v1/messages", post(respond))
        .with_state(mock.clone());
    let server = Server(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    }));
    (mock, base, server)
}

#[tokio::test]
async fn git_init_keeps_project_memory_on_resume_and_in_new_sessions() {
    use std::fs;

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("project");
    fs::create_dir(&workspace).unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    let context = ServiceContext::open(paths.clone(), Arc::new(EnvironmentCredentials)).unwrap();
    let memory_dir = || {
        FileMemory::workspace(&context, &workspace)
            .unwrap()
            .directory
    };
    let plain = memory_dir();
    fs::create_dir_all(&plain).unwrap();
    fs::write(plain.join("MEMORY.md"), "plain-before-init").unwrap();
    let (mock, base, _server) = serve(
        "openai",
        vec![(
            "Bash",
            json!({"command":"git init -q && git rev-parse --is-inside-work-tree"}),
        )],
    )
    .await;
    let turn = |resume| {
        run(
            &paths.data_dir,
            &workspace,
            &base,
            "openai",
            "bypassPermissions",
            resume,
            false,
        )
    };
    turn(None).await;
    assert!(workspace.join(".git/HEAD").is_file());
    {
        let requests = mock.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            2,
            "expected the worker to continue after Bash"
        );
        assert!(initial_users(&requests[0])[1].contains("plain-before-init"));
        assert!(requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool" && m["content"].to_string().contains("true")));
    }

    assert_eq!(plain, memory_dir());
    fs::write(plain.join("MEMORY.md"), "plain-after-init").unwrap();
    let id = context.db.latest_code(&workspace).unwrap().unwrap().id;
    turn(Some(&id)).await;
    turn(None).await;

    let requests = mock.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let resumed = requests[2]["messages"].to_string();
    assert!(resumed.contains("plain-before-init") && resumed.contains("plain-after-init"));
    let [_, fresh] = initial_users(&requests[3]);
    assert!(fresh.contains("plain-after-init") && !fresh.contains("plain-before-init"));
}
