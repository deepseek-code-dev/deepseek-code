use super::*;

#[test]
fn rust_workspace_searches_get_more_time_without_overriding_explicit_deadlines() {
    use session::request_timeout_secs;
    let mut input = json!({"server":"bin/rust-analyzer","language_id":"rust"});
    for op in [
        "references",
        "findReferences",
        "goToImplementation",
        "incomingCalls",
        "workspaceSymbol",
    ] {
        input["operation"] = json!(op);
        assert_eq!(request_timeout_secs(&input).unwrap(), 90);
    }
    input["operation"] = json!("documentSymbol");
    assert_eq!(request_timeout_secs(&input).unwrap(), 30);
    input["operation"] = json!("findReferences");
    input["server"] = json!("another-server");
    assert_eq!(request_timeout_secs(&input).unwrap(), 30);
    input["server"] = json!("rust-analyzer.exe");
    for seconds in [1, 30, 120] {
        input["timeout_secs"] = json!(seconds);
        assert_eq!(request_timeout_secs(&input).unwrap(), seconds);
    }
    for value in [json!(0), json!(121), json!(1.5), json!("30"), Value::Null] {
        input["timeout_secs"] = value;
        assert!(request_timeout_secs(&input).is_err());
    }
}

// Passive feedback deliberately skips busy pool locks and waits only a few
// milliseconds for push notifications. Synchronize on the observable
// diagnostic, not scheduler timing, while retaining a hard failure bound.
async fn await_feedback(cwd: &str, file: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(value) = passive_feedback(cwd, file).await {
                return value;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("Approved server did not publish expected diagnostics within 5 seconds")
}

#[tokio::test]
async fn passive_feedback_reuses_approved_server_versions_deduplicates_and_clears() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    let path = dir.path().join("test.ts");
    std::fs::write(&path, "const text = '中文😀';").unwrap();
    // A configured executable is not authorization to start it on a Read.
    configure(
        cwd,
        vec![json!({"command":"must-not-be-started","extensionToLanguage":{".ts":"typescript"}})],
    )
    .unwrap();
    assert!(passive_feedback(cwd, "test.ts").await.is_none());
    assert!(!dir.path().join("protocol.jsonl").exists());
    let script = SERVER.replace("if(m.method==='exit')", r#"
 if(m.method==='textDocument/didChange'){
   const version=m.params.textDocument.version;
   const diagnostic={message:'新的诊断😀',severity:1,range:{start:{line:0,character:4},end:{line:0,character:6}}};
   send({method:'textDocument/publishDiagnostics',params:{uri,version:version-1,diagnostics:[{message:'STALE'}]}});
   const result={method:'textDocument/publishDiagnostics',params:{uri,version,diagnostics:m.params.contentChanges[0].text==='fixed'?[]:[diagnostic]}};
   if(m.params.contentChanges[0].text.startsWith('changed')){
     // Hold the current-version notification until the test releases it, so
     // the first passive deadline deterministically sees only stale data.
     let released=false;
     const release=()=>{if(!released && fs.existsSync('release-diagnostic')){released=true;watcher.close();send(result);}};
     const watcher=fs.watch('.',release); release();
   } else { send(result); }
   continue;
 }
 if(m.method==='exit')"#);
    let input = json!({"server":"node","args":["-e",script],"filePath":"test.ts","operation":"hover","line":1,"character":1,"timeout_secs":10});
    execute(input.clone(), cwd).await.unwrap();
    let first = await_feedback(cwd, "test.ts").await;
    assert_eq!(first["diagnostics"][0]["message"], "fixture diagnostic");
    assert!(passive_feedback(cwd, "test.ts").await.is_none());
    std::fs::write(&path, "changed 中文😀").unwrap();
    assert!(passive_feedback(cwd, "test.ts").await.is_none());
    std::fs::write(dir.path().join("release-diagnostic"), "release").unwrap();
    let changed = await_feedback(cwd, "test.ts").await;
    assert_eq!(changed["diagnostics"][0]["message"], "新的诊断😀");
    assert_eq!(changed["diagnostics"][0]["range"]["start"]["character"], 4);
    assert!(!changed.to_string().contains("STALE"));
    assert!(passive_feedback(cwd, "test.ts").await.is_none());
    std::fs::write(&path, "fixed").unwrap();
    let cleared = await_feedback(cwd, "test.ts").await;
    assert_eq!(cleared["cleared"], true);
    assert!(passive_feedback(cwd, "test.ts").await.is_none());
    let mut close = input;
    close["reuse"] = json!(false);
    execute(close, cwd).await.unwrap();
    let protocol = std::fs::read_to_string(dir.path().join("protocol.jsonl")).unwrap();
    assert_eq!(
        protocol
            .lines()
            .filter(|line| line.contains("\"method\":\"initialize\""))
            .count(),
        1
    );
    assert!(protocol.contains("changed 中文😀"));
}

#[tokio::test]
async fn python_server_gets_the_project_environment_or_a_choice() {
    // The test itself may run inside an activated environment.
    if std::env::var_os("VIRTUAL_ENV").is_some() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let cwd = root.to_str().unwrap();
    std::fs::write(root.join("main.py"), "x = 1").unwrap();
    let select = |extra: Value| {
        let mut input = json!({"path":"main.py"});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let note = select_python_environment(&mut input, cwd);
        (input["env"]["VIRTUAL_ENV"].clone(), note)
    };
    assert_eq!(select(json!({})).0, Value::Null);
    for name in ["one", "two"] {
        std::fs::create_dir(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("pyvenv.cfg"), "").unwrap();
        let (found, note) = select(json!({}));
        if name == "one" {
            assert_eq!(found, json!(root.join("one")));
            assert!(note.unwrap().is_none());
        } else {
            assert_eq!(found, Value::Null);
            let note = note.unwrap().unwrap();
            assert!(note.contains("pythonEnv") && note.contains("two"), "{note}");
        }
    }
    assert_eq!(
        select(json!({"pythonEnv":"two"})).0,
        json!(root.join("two"))
    );
    assert!(select(json!({"pythonEnv":"missing"})).1.is_err());
    let configured = json!({"env":{"VIRTUAL_ENV":"/configured", "OTHER":"1"}});
    assert_eq!(select(configured).0, "/configured");
}

#[tokio::test]
async fn cancelled_partial_frame_preserves_unicode_message() {
    let value = json!({"result":"\u{4e2d}\u{6587}\u{1f600}"});
    let body = serde_json::to_vec(&value).unwrap();
    let frame = [
        format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes(),
        body,
    ]
    .concat();
    // Cancel inside every header/body position, including a split UTF-8
    // codepoint, then verify the next coalesced frame remains aligned.
    for split in 1..frame.len() {
        let (mut sender, receiver) = tokio::io::duplex(4096);
        let mut reader = BufReader::new(receiver);
        let mut pending = Vec::new();
        sender.write_all(&frame[..split]).await.unwrap();
        let mut read = Box::pin(receive_buffered(&mut reader, &mut pending));
        // Poll until Pending after consuming the available prefix; no clock
        // delay is required to establish that cancellation occurs mid-frame.
        std::future::poll_fn(|cx| {
            assert!(std::future::Future::poll(read.as_mut(), cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        drop(read);
        assert_eq!(pending, frame[..split]);
        sender.write_all(&frame[split..]).await.unwrap();
        sender.write_all(&frame).await.unwrap();
        assert_eq!(
            receive_buffered(&mut reader, &mut pending).await.unwrap(),
            value
        );
        assert_eq!(
            receive_buffered(&mut reader, &mut pending).await.unwrap(),
            value
        );
    }
}

// The mock enforces initialization and document synchronization, and records the
// protocol so tests check actual subprocess requests rather than method mappings.
const SERVER: &str = r#"
const fs = require('fs');
let buffer=Buffer.alloc(0), initialized=false, opened=false, uri;
function send(m) { const b=JSON.stringify({jsonrpc:'2.0',...m});process.stdout.write('Content-Length: '+Buffer.byteLength(b)+'\r\n\r\n'+b); }
process.stdin.on('data',chunk=>{buffer=Buffer.concat([buffer,chunk]);while(true){
 let end=buffer.indexOf('\r\n\r\n');if(end<0)return;
 let length=Number(buffer.subarray(0,end).toString().match(/Content-Length: (\d+)/i)[1]);
 if(buffer.length<end+4+length)return;
 let m=JSON.parse(buffer.subarray(end+4,end+4+length));buffer=buffer.subarray(end+4+length);
 fs.appendFileSync('protocol.jsonl',JSON.stringify(m)+'\n');
 if(m.method==='initialize'){send({id:m.id,result:{capabilities:{}}});continue;}
 if(m.method==='initialized'){initialized=true;continue;}
 if(m.method==='textDocument/didOpen'){
   if(!initialized)process.exit(12);opened=true;uri=m.params.textDocument.uri;
   send({method:'textDocument/publishDiagnostics',params:{uri,diagnostics:[{message:'fixture diagnostic',severity:2,range:{start:{line:0,character:0},end:{line:0,character:1}}}]}});
   send({id:'config',method:'workspace/configuration',params:{items:[{section:'fixture.enabled'}]}});
   continue;
 }
 if(m.method==='exit'){process.exit(0);}
 if(!m.method)continue;
 if(m.id){
  if(!opened)process.exit(13);
  let result=m.method==='shutdown'?null:{method:m.method,params:m.params};
  if(m.method==='textDocument/prepareCallHierarchy')result=[{name:'first',kind:12,uri,range:{start:{line:0,character:0},end:{line:0,character:1}},selectionRange:{start:{line:0,character:0},end:{line:0,character:1}}},{name:'second',kind:12,uri}];
  if(m.method.startsWith('callHierarchy/'))result=[{from:m.params.item,fromRanges:[]}];
  send({id:m.id,result});
 }
}});
"#;

#[tokio::test]
async fn content_modified_retries_once_resyncs_and_preserves_pool_and_progress() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    std::fs::write(dir.path().join("sample.ts"), "old").unwrap();
    let script = SERVER.replace("if(m.method==='exit')", r#"
    if(m.method==='textDocument/definition') {
      if (!global.attempt) {
        global.attempt=1;
        fs.writeFileSync('sample.ts','changed');
        send({method:'$/progress',params:{token:7,value:{kind:'begin',title:'Indexing'}}});
        send({id:m.id,error:{code:-32801,message:'ContentModified'}});continue;
      }
      if (global.attempt++===1) {send({id:m.id,result:[]});continue;}
      send({method:'$/progress',params:{token:7,value:{kind:'end'}}});
      send({id:m.id,result:[{uri,range:{start:{line:0,character:1},end:{line:0,character:2}}}]});continue;
    }
    if(m.method==='textDocument/references') {send({id:m.id,error:{code:-32801,message:'changed again'}});continue;}
    if(m.method==='textDocument/hover') {send({id:m.id,error:{code:-32800,message:'cancelled'}});continue;}
    if(m.method==='exit')"#);
    let mut input = json!({"filePath":"sample.ts","server":"node","args":["-e",script],"operation":"goToDefinition","line":1,"character":1,"timeout_secs":4});
    let first = execute(input.clone(), cwd).await.unwrap();
    assert_eq!(first["result"], json!([]));
    assert_eq!(first["indexing"], true);
    assert_eq!(first["complete"], false);
    let snapshot = status(cwd).await.unwrap();
    assert_eq!(snapshot["servers"][0]["indexing"], true);
    assert!(snapshot["servers"][0]["pid"].is_number());
    for (op, code) in [("findReferences", "-32801"), ("hover", "-32800")] {
        input["operation"] = json!(op);
        assert!(execute(input.clone(), cwd)
            .await
            .unwrap_err()
            .to_string()
            .contains(code));
    }
    input["operation"] = json!("goToDefinition");
    let done = execute(input.clone(), cwd).await.unwrap();
    assert_eq!(done["complete"], true);
    assert_eq!(done["position_base"], 1);
    assert_eq!(done["result"][0]["character"], 2);
    input["raw"] = json!(true);
    input["reuse"] = json!(false);
    let raw = execute(input, cwd).await.unwrap();
    assert_eq!(raw["position_base"], 0);
    assert_eq!(raw["result"][0]["range"]["start"]["character"], 1);
    let log = std::fs::read_to_string(dir.path().join("protocol.jsonl")).unwrap();
    assert_eq!(log.matches("\"method\":\"initialize\"").count(), 1);
    assert_eq!(log.matches("textDocument/references").count(), 2);
    assert_eq!(log.matches("textDocument/didChange").count(), 2);
    assert!(log.contains("\"text\":\"changed\""));
}

#[tokio::test]
async fn rust_analyzer_waits_for_initial_status_even_if_answer_arrives_first() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sample.rs"), "fn sample() {}").unwrap();
    let script = SERVER
        .replace(
            "capabilities:{}",
            "capabilities:{},serverInfo:{name:'rust-analyzer'}",
        )
        .replace(
            "if(m.method==='exit')",
            r#"
    if(m.method==='textDocument/hover') {
      if (!global.indexed) {
        send({id:m.id,result:null});
        global.indexed=true;
        send({method:'experimental/serverStatus',params:{quiescent:true}});
      } else send({id:m.id,result:{contents:'sample'}});
      continue;
    }
    if(m.method==='exit')"#,
        );
    let input = json!({"filePath":"sample.rs","server":"node","args":["-e",script],"operation":"hover","line":1,"character":4,"reuse":false});
    let found = execute(input, dir.path().to_str().unwrap()).await.unwrap();
    assert_eq!(found["complete"], true);
    assert_eq!(found["result"]["contents"], "sample");
}

#[tokio::test]
async fn an_answer_given_while_indexing_is_asked_again_when_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sample.ts"), "text").unwrap();
    let script = SERVER.replace("if(m.method==='exit')", r#"
    if(m.method==='textDocument/references') {
      if (global.indexed) {send({id:m.id,result:[{uri,range:{start:{line:0,character:1},end:{line:0,character:2}}}]});continue;}
      send({method:'$/progress',params:{token:7,value:{kind:'begin',title:'Indexing'}}});
      send({id:m.id,result:[]});
      setTimeout(()=>{global.indexed=true;send({method:'$/progress',params:{token:7,value:{kind:'end'}}});},300);
      continue;
    }
    if(m.method==='exit')"#);
    let input = json!({"filePath":"sample.ts","server":"node","args":["-e",script],"operation":"findReferences","line":1,"character":1});
    let found = execute(input, dir.path().to_str().unwrap()).await.unwrap();
    assert_eq!(found["complete"], true);
    assert_eq!(found["result"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn status_observes_busy_pid_without_exposing_launch_options_or_stale_entries() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    std::fs::write(dir.path().join("sample.ts"), "sample").unwrap();
    let script = SERVER.replace(
        "if(m.method==='exit')",
        r#"
    if(m.method==='textDocument/hover') {
        send({method:'experimental/serverStatus',params:{quiescent:false}});continue;
    }
    if(m.method==='exit')"#,
    );
    let input = json!({"path":"sample.ts","operation":"hover","server":"node","args":["-e",script],"env":{"EXAMPLE":"hidden-marker"}});
    let workspace = cwd.to_owned();
    let task = tokio::spawn(async move { execute(input, &workspace).await });
    let snapshot = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let snapshot = status(cwd).await.unwrap();
            if snapshot["servers"][0]["indexing"] == true {
                break snapshot;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(snapshot["servers"][0]["state"], "busy");
    assert!(!snapshot.to_string().contains("hidden-marker"));
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(status(cwd).await.unwrap()["servers"], json!([]));
}

#[tokio::test]
async fn retry_does_not_reset_deadline_and_init_stderr_is_sanitized() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    std::fs::write(dir.path().join("sample.ts"), "test").unwrap();
    let script = SERVER.replace(
        "if(m.method==='exit')",
        r#"
    if(m.method==='textDocument/hover') {
        setTimeout(()=>send({id:m.id,error:{code:-32801,message:'retry'}}),650);continue;
    }
    if(m.method==='exit')"#,
    );
    let mut input = json!({"path":"sample.ts","server":"node","args":["-e",script],"operation":"hover","timeout_secs":1});
    let err = execute(input.clone(), cwd).await.unwrap_err();
    assert!(err.to_string().contains("total timeout_secs"), "{err}");
    input["args"] = json!([
        "-e",
        "console.error('permission denied hidden-marker');process.exit(1)"
    ]);
    let err = execute(input, cwd).await.unwrap_err().to_string();
    assert!(
        err.contains("Permission denied.")
            && !err.contains("hidden-marker")
            && !err.contains("lsp install"),
        "{err}"
    );
}

#[tokio::test]
async fn missing_rust_analyzer_reports_fix_and_original_request_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    std::fs::write(dir.path().join("sample.rs"), "fn foo() {}\n").unwrap();
    let launcher = dir.path().join("launcher.js");
    std::fs::write(&launcher, r#"console.error("error: Unknown binary 'rust-analyzer' in official toolchain 'stable-x86_64-unknown-linux-gnu'.\nhidden-marker"); process.exit(1)"#).unwrap();
    let input = json!({"filePath":"sample.rs","server":"node","args":[launcher],"operation":"findReferences","line":1,"character":4,"reuse":false});
    let err = execute(input.clone(), cwd).await.unwrap_err().to_string();
    assert!(err.starts_with("rust-analyzer is not installed in the active Rust toolchain.\nFix: dcl lsp install rust --yes\nToolchain: stable-x86_64-unknown-linux-gnu\n"), "{err}");
    assert!(
        err.contains("retry the original LSP call once with the same arguments"),
        "{err}"
    );
    assert!(
        !err.contains("closed stdout") && !err.contains("hidden-marker"),
        "{err}"
    );

    // Replace the missing component without changing the session or its input.
    std::fs::write(launcher, SERVER).unwrap();
    let reply = execute(input, cwd).await.unwrap();
    assert_eq!(reply["operation"], "findReferences");
    assert_eq!(reply["complete"], true);
}

#[test]
fn external_rust_analysis_uses_nearest_manifest_without_overriding_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("session");
    let project = dir.path().join("external");
    let file = project.join("src/lib.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(dir.path().join("Cargo.toml"), "[workspace]").unwrap();
    std::fs::write(project.join("Cargo.toml"), "[package]").unwrap();
    let mut input = json!({"server":"rust-analyzer","language_id":"rust"});
    assert_eq!(session::analysis_root(&input, &root, &file), project);
    assert_eq!(
        session::analysis_root(&input, dir.path(), &file),
        dir.path()
    );
    input["workspace_folder"] = json!("configured");
    assert_eq!(session::analysis_root(&input, &root, &file), root);
    let other = json!({"server":"custom","language_id":"rust"});
    assert_eq!(session::analysis_root(&other, &root, &file), root);
}

#[test]
fn rust_defaults_avoid_compilation_but_allow_reload() {
    let options = servers::initialization_options(servers::by_id("rust").unwrap()).unwrap();
    assert_eq!(options["cachePriming"]["enable"], false);
    assert_eq!(options["cargo"]["buildScripts"]["enable"], false);
    assert_eq!(options["cargo"]["autoreload"], true);
    assert_eq!(options["procMacro"]["enable"], false);
    assert_eq!(options["checkOnSave"], false);
}

#[test]
fn only_default_rust_workspace_searches_start_primed() {
    let defaults = servers::initialization_options(servers::by_id("rust").unwrap()).unwrap();
    let options = |operation: &str, options: &Value, low_memory: bool| {
        let input = json!({"server":"rust-analyzer","language_id":"rust","operation":operation,"initialization_options":options});
        session::startup_options(&input, low_memory)
    };
    for operation in [
        "findReferences",
        "goToImplementation",
        "incomingCalls",
        "workspaceSymbol",
    ] {
        let mut primed = options(operation, &defaults, false);
        assert_eq!(primed["cachePriming"]["enable"], true, "{operation}");
        assert!((1..=4).contains(&primed["cachePriming"]["numThreads"].as_u64().unwrap()));
        primed["cachePriming"] = defaults["cachePriming"].clone();
        assert_eq!(primed, defaults);
        assert_eq!(options(operation, &defaults, true), defaults);
    }
    for operation in ["goToDefinition", "hover", "documentSymbol", "diagnostics"] {
        assert_eq!(options(operation, &defaults, false), defaults);
    }
    let custom = json!({"cachePriming":{"enable":false}});
    assert_eq!(options("findReferences", &custom, false), custom);
}

#[test]
fn plugin_rust_analyzer_inherits_defaults_unless_overridden() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    let options = |server: Value| {
        configure(cwd, vec![server]).unwrap();
        let mut input = json!({"path":"src/lib.rs"});
        apply_configuration(runtime(), &mut input, cwd).unwrap();
        input.get("initialization_options").cloned()
    };
    let mut server = json!({"command":"rust-analyzer","extensionToLanguage":{ ".rs":"rust" }});
    assert_eq!(
        options(server.clone()),
        servers::initialization_options(servers::by_id("rust").unwrap())
    );
    server["command"] = json!("other-server");
    assert_eq!(options(server.clone()), None);
    server["command"] = json!("bin/rust-analyzer.exe");
    server["initializationOptions"] = json!({"checkOnSave":true});
    assert_eq!(options(server), Some(json!({"checkOnSave":true})));
    configure(cwd, vec![]).unwrap();
}

async fn fixture(operation: &str) -> (Value, Vec<Value>) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("test.ts"),
        "function greet() {}\ngreet();\n",
    )
    .unwrap();
    let result=execute(json!({"server":"node","args":["-e",SERVER],"filePath":"test.ts","operation":operation,"line":2,"character":3,"settings":{"fixture":{"enabled":true}},"query":"greet","timeout_secs":10,"reuse":false}),dir.path().to_str().unwrap()).await.unwrap();
    let protocol = std::fs::read_to_string(dir.path().join("protocol.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (result, protocol)
}

#[tokio::test]
async fn official_operations_use_correct_positions_and_close_cleanly() {
    for (operation, method) in [
        ("goToDefinition", "textDocument/definition"),
        ("findReferences", "textDocument/references"),
        ("hover", "textDocument/hover"),
        ("documentSymbol", "textDocument/documentSymbol"),
        ("workspaceSymbol", "workspace/symbol"),
        ("goToImplementation", "textDocument/implementation"),
    ] {
        let (result, protocol) = fixture(operation).await;
        assert_eq!(result["result"]["method"], method);
        if matches!(
            operation,
            "goToDefinition" | "findReferences" | "hover" | "goToImplementation"
        ) {
            assert_eq!(
                result["result"]["params"]["position"],
                json!({"line":1,"character":2})
            );
        }
        if operation == "workspaceSymbol" {
            assert_eq!(result["result"]["params"], json!({"query":"greet"}));
        }
        assert!(protocol
            .iter()
            .any(|m| m["id"] == "config" && m["result"] == json!([true])));
        let methods: Vec<_> = protocol
            .iter()
            .filter_map(|m| m["method"].as_str())
            .collect();
        assert!(methods.ends_with(&["textDocument/didClose", "shutdown", "exit"]));
    }
}

#[tokio::test]
async fn call_hierarchy_queries_every_prepared_item() {
    for operation in ["incomingCalls", "outgoingCalls"] {
        let (result, protocol) = fixture(operation).await;
        assert_eq!(result["result"].as_array().unwrap().len(), 2);
        let method = format!("callHierarchy/{operation}");
        assert_eq!(protocol.iter().filter(|m| m["method"] == method).count(), 2);
        assert_eq!(result["result"][0]["from"]["name"], "first");
    }
    let (result, _) = fixture("prepareCallHierarchy").await;
    assert_eq!(result["result"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn push_diagnostics_are_returned_without_unsupported_pull_request() {
    let (result, protocol) = fixture("diagnostics").await;
    assert_eq!(
        result["result"]["items"][0]["message"],
        "fixture diagnostic"
    );
    assert!(!protocol
        .iter()
        .any(|m| m["method"] == "textDocument/diagnostic"));
}

#[tokio::test]
async fn unresponsive_server_is_bounded_and_bad_positions_rejected() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("test.rs"), "fn main() {}\n").unwrap();
    let input = json!({"server":"node","args":["-e","setInterval(()=>{},10000)"],"path":"test.rs","operation":"hover","timeout_secs":1});
    let start = std::time::Instant::now();
    let error = execute(input, dir.path().to_str().unwrap())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("timed out"));
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    let error = execute(
        json!({"filePath":"test.rs","operation":"hover","line":0}),
        dir.path().to_str().unwrap(),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("at least 1"));
}

#[tokio::test]
async fn plugin_configuration_reuses_server_and_syncs_changed_documents() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    let file = dir.path().join("fixture.custom");
    std::fs::write(&file, "first").unwrap();
    let config = json!({"name":"fixture","command":"node","args":["-e",SERVER],"extensionToLanguage":{".custom":"fixture"},"env":{"LSP_FIXTURE":"1"},"settings":{"fixture":{"enabled":true}}});
    configure(cwd, vec![config.clone()]).unwrap();
    let input = json!({"filePath":"fixture.custom","operation":"hover"});
    execute(input.clone(), cwd).await.unwrap();
    configure(cwd, vec![config]).unwrap();
    execute(input.clone(), cwd).await.unwrap();
    std::fs::write(&file, "changed").unwrap();
    let mut input = input;
    input["reuse"] = json!(false);
    execute(input, cwd).await.unwrap();
    let protocol: Vec<Value> = std::fs::read_to_string(dir.path().join("protocol.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        protocol
            .iter()
            .filter(|m| m["method"] == "initialize")
            .count(),
        1
    );
    assert_eq!(
        protocol
            .iter()
            .filter(|m| m["method"] == "textDocument/didOpen")
            .count(),
        1
    );
    let change = protocol
        .iter()
        .find(|m| m["method"] == "textDocument/didChange")
        .unwrap();
    assert_eq!(change["params"]["textDocument"]["version"], 2);
    assert_eq!(change["params"]["contentChanges"][0]["text"], "changed");
    assert!(protocol.iter().any(|m| m["method"] == "exit"));
}

#[tokio::test]
#[ignore = "requires rust-analyzer and an external Rust method call site"]
async fn installed_rust_analyzer_resolves_external_call() {
    let cwd = std::env::var("LSP_TEST_WORKSPACE").unwrap();
    let file = std::env::var("LSP_TEST_FILE").unwrap();
    let line: u32 = std::env::var("LSP_TEST_LINE").unwrap().parse().unwrap();
    let character: u32 = std::env::var("LSP_TEST_CHARACTER")
        .unwrap()
        .parse()
        .unwrap();
    // Name one operation to time it on a cold server.
    let operations = std::env::var("LSP_TEST_OPERATIONS")
        .unwrap_or("documentSymbol,goToDefinition,findReferences,hover".into());
    let last = operations.split(',').count() - 1;
    for (index, operation) in operations.split(',').enumerate() {
        let input = json!({"filePath":file,"operation":operation,"line":line,"character":character,"reuse":index!=last});
        let start = std::time::Instant::now();
        let reply = execute(input, &cwd).await.unwrap();
        eprintln!("{operation} took {} ms", start.elapsed().as_millis());
        if operation != "documentSymbol" {
            assert_eq!(reply["complete"], true, "{reply}");
        }
        let result = &reply["result"];
        assert!(!result.is_null() && result != &json!([]), "{reply}");
        if operation != "documentSymbol" {
            eprintln!(
                "{operation}: {}",
                result.to_string().chars().take(480).collect::<String>()
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires an externally installed TypeScript LSP and a read-only workspace"]
async fn installed_typescript_server_reads_real_workspace() {
    let server = std::env::var("LSP_TEST_SERVER_JS").expect("LSP_TEST_SERVER_JS");
    let workspace = std::env::var("LSP_TEST_WORKSPACE").expect("LSP_TEST_WORKSPACE");
    let file = std::env::var("LSP_TEST_FILE").expect("LSP_TEST_FILE");
    let tsserver = std::env::var("LSP_TEST_TSSERVER").expect("LSP_TEST_TSSERVER");
    let line: u64 = std::env::var("LSP_TEST_LINE")
        .unwrap_or("1".into())
        .parse()
        .unwrap();
    let character: u64 = std::env::var("LSP_TEST_CHARACTER")
        .unwrap_or("14".into())
        .parse()
        .unwrap();
    let query = std::env::var("LSP_TEST_QUERY").unwrap_or("EXPLICIT_SPACE".into());
    for operation in [
        "documentSymbol",
        "hover",
        "goToDefinition",
        "findReferences",
        "workspaceSymbol",
        "prepareCallHierarchy",
        "incomingCalls",
        "outgoingCalls",
        "goToImplementation",
    ] {
        let result=execute(json!({"server":"node","args":[server,"--stdio"],"filePath":file,"operation":operation,"line":line,"character":character,"query":query,"initialization_options":{"tsserver":{"path":tsserver}},"timeout_secs":90,"reuse":operation!="goToImplementation"}),&workspace).await.unwrap();
        println!("{operation}: {}", result["result"]);
        if operation == "documentSymbol" {
            assert!(!result["result"].as_array().unwrap().is_empty());
        }
    }
}
#[tokio::test]
async fn framing_handles_unicode_and_rejects_oversize() {
    let (mut sender, receiver) = tokio::io::duplex(4096);
    let message = json!({"jsonrpc":"2.0","id":2,"result":"中文"});
    send(&mut sender, &message).await.unwrap();
    assert_eq!(
        receive(&mut BufReader::new(receiver)).await.unwrap(),
        message
    );
    let (mut sender, receiver) = tokio::io::duplex(4096);
    sender
        .write_all(b"Content-Length: 99999999\r\n\r\n")
        .await
        .unwrap();
    assert!(receive(&mut BufReader::new(receiver)).await.is_err());
}
#[tokio::test]
async fn real_stdio_fixture_runs_initialize_query_and_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("test.rs"), "fn main() {}\n").unwrap();
    let script = r#"let buffer=Buffer.alloc(0);process.stdin.on('data',chunk=>{buffer=Buffer.concat([buffer,chunk]);while(true){let end=buffer.indexOf('\r\n\r\n');if(end<0)return;let length=Number(buffer.subarray(0,end).toString().match(/Content-Length: (\d+)/i)[1]);if(buffer.length<end+4+length)return;let m=JSON.parse(buffer.subarray(end+4,end+4+length));buffer=buffer.subarray(end+4+length);if(m.id){let result=m.method==='initialize'?{capabilities:{}}:m.method==='shutdown'?null:{contents:'fixture hover'};let body=JSON.stringify({jsonrpc:'2.0',id:m.id,result});process.stdout.write('Content-Length: '+Buffer.byteLength(body)+'\r\n\r\n'+body);}if(m.method==='exit')process.exit(0);}});"#;
    let result=execute(json!({"server":"node","args":["-e",script],"path":"test.rs","language_id":"rust","operation":"hover","line":0,"character":3,"reuse":false}),dir.path().to_str().unwrap()).await.unwrap();
    assert_eq!(result["result"]["contents"], "fixture hover");
}
