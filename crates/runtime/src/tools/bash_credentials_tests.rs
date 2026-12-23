use super::*;
use serde_json::json;

#[test]
fn bash_commands_mask_inputs_echoes_and_hook_context() {
    let mut input =
        json!({"commands":[{"command":"echo hello"},{"command":"const pw = 'fixturePass';"}]});
    let mut output =
        json!({"results":[{"stdout":"fixturePass"},{"hook_context":"fixturePass"}]}).to_string();
    completed(&mut input, &mut output);
    assert!(!input.to_string().contains("fixturePass"));
    assert!(!output.contains("fixturePass"));
    assert_eq!(input["commands"][0]["command"], "echo hello");
}

#[test]
fn login_outputs_are_masked_even_without_command_history() {
    for (raw, expected) in [
        (
            r#"filled [ 'account', 'fixture\'s, ] text' ]"#,
            "filled [ 'account', '[REDACTED]' ]",
        ),
        (
            "filled: [\n  \"account\",\n  `fixture pass`\n]",
            "filled: [\n  \"account\",\n  `[REDACTED]`\n]",
        ),
        (
            r#"["name@example.test","fixture123"]"#,
            r#"["name@example.test","[REDACTED]"]"#,
        ),
        (
            "filled [ 'account', '$fixture' ]",
            "filled [ 'account', '[REDACTED]' ]",
        ),
        (
            r#"[{type:'text',value:'account'},{type:'password',id:1,value:'fixture123'}]"#,
            r#"[{type:'text',value:'account'},{type:'password',id:1,value:'[REDACTED]'}]"#,
        ),
        (
            r#"{"value":"fixture123","type":"password"}"#,
            r#"{"value":"[REDACTED]","type":"password"}"#,
        ),
        (
            "INFO email code key=fixture-key code=012345 ttl=600",
            "INFO email code key=[REDACTED] code=[REDACTED] ttl=600",
        ),
        (
            "OTP: 0123 verification_code='12345678' emailCode=012345 邮箱验证码：012345",
            "OTP: [REDACTED] verification_code='[REDACTED]' emailCode=[REDACTED] 邮箱验证码：[REDACTED]",
        ),
    ] {
        let mut preview = raw.to_owned();
        stored(None, Some(&mut preview));
        assert_eq!(preview, expected);
        assert_eq!(display(&preview), expected);
    }
}

#[test]
fn login_scripts_mask_presentation_and_echoes_not_execution() {
    let command = r#"node <<'JS'
const [user, password] = ['account', 'fixturePair'];
const pw = 'fixturePass'; set(inputs[1], 'fixtureAlt');
inputs[1].value = `fixtureValue`; fill('password', 'fixtureField');
JS"#;
    let execution = json!({"command":command, "description":"login"});
    let mut shown = execution.clone();
    let mut output = json!({
        "stdout":"filled [ 'account', 'fixtureOutput' ]\nfixturePass\nfixtureKey\n012345",
        "stderr":"email code key=fixtureKey code=012345\nfixtureOutput",
        "exit_code": 0
    })
    .to_string();
    completed(&mut shown, &mut output);
    assert_eq!(execution["command"], command);
    assert_eq!(shown, display_input("Bash", execution.clone()));
    assert!(!shown.to_string().contains("fixture"));
    assert!(!output.contains("fixture") && !output.contains("012345"));
    let result: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(result["exit_code"], 0);
    let mut trace = json!({"name":"Bash","input":execution,"arguments":execution.to_string()});
    block(&mut trace);
    assert_eq!(trace["input"], shown);
    assert_eq!(trace["arguments"], shown.to_string());
    let mut window = json!({"items":[
        {"type":"function_call","name":"functions.Bash","call_id":"c","arguments":execution.to_string()},
        {"type":"function_call_output","call_id":"c","output":[
            {"type":"output_text","text":"filled [ 'account', 'fixtureOutput' ]"},
            {"type":"text","text":"email code key=fixtureKey code=012345"}
        ]}
    ]});
    native(&mut window);
    let safe = window.to_string();
    assert!(!safe.contains("fixture") && !safe.contains("012345"));
}

#[test]
fn masks_database_credentials_without_touching_execution_or_options() {
    for (command, expected) in [
        (
            "mysql -uroot -p'fixture one' -P3306 db",
            "mysql -uroot -p'[REDACTED]' -P3306 db",
        ),
        (
            "+ /usr/bin/mysql '-pfixture one' -e 'select 1'",
            "+ /usr/bin/mysql '-p[REDACTED]' -e 'select 1'",
        ),
        (
            "PGPASSWORD=fixture\\ one psql -p 5432",
            "PGPASSWORD=[REDACTED] psql -p 5432",
        ),
        (
            "MYSQL_PWD='fixture; two' mysql -p",
            "MYSQL_PWD='[REDACTED]' mysql -p",
        ),
        (
            "mysqldump --password=fixture123 db",
            "mysqldump --password=[REDACTED] db",
        ),
        (
            "psql 'postgresql://alice:fixture123@db:5432/name'",
            "psql 'postgresql://alice:[REDACTED]@db:5432/name'",
        ),
        (
            "redis-cli -p 6380 -a fixture123 ping",
            "redis-cli -p 6380 -a [REDACTED] ping",
        ),
        (
            "redis-server --requirepass 'fixture 123' --port 6379",
            "redis-server --requirepass '[REDACTED]' --port 6379",
        ),
        (
            "redis-cli CONFIG SET requirepass fixture123",
            "redis-cli CONFIG SET requirepass [REDACTED]",
        ),
        ("requirepass\nfixture123\nOK", "requirepass\n[REDACTED]\nOK"),
        (
            "1) \"requirepass\"\n2) \"fixture123\"",
            "1) \"requirepass\"\n2) \"[REDACTED]\"",
        ),
        (
            r#"{"password":"fixture one","port":4321}"#,
            r#"{"password":"[REDACTED]","port":4321}"#,
        ),
    ] {
        let input = json!({"command":command,"timeout":1000});
        let shown = display_input("Bash", input.clone());
        assert_eq!(shown["command"], expected);
        assert_eq!(display_input("Bash", shown.clone()), shown);
        assert_eq!(input["command"], command);
        assert_eq!(shown["timeout"], 1000);
    }
}

#[test]
fn authentication_headers_and_xtrace_are_masked_before_rendering() {
    let mut input = json!({"command":"curl -u 'alice:fixture one' -H 'Authorization: Bearer fixtureABC' -H 'Accept: application/json' https://example.test"});
    let mut raw = format!(
        "Error: {}\npost: fixtureABC",
        json!({
            "stdout":"fixture one\nfixtureXYZ\nOK",
            "stderr":"+ export TOKEN=fixtureXYZ\n+ curl -H 'Authorization: Basic fixtureB64==' -H 'X-API-Key: fixtureKey'\n+ echo fixtureXYZ",
            "exit_code":7
        })
    );
    completed(&mut input, &mut raw);
    assert!(!input.to_string().contains("fixture"));
    assert!(input["command"]
        .as_str()
        .unwrap()
        .contains("Accept: application/json"));
    assert!(!raw.contains("fixture"), "{raw}");
    let value: Value = serde_json::from_str(
        raw.strip_prefix("Error: ")
            .unwrap()
            .strip_suffix("\npost: [REDACTED]")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(value["exit_code"], 7);
    assert_eq!(value["stdout"], "[REDACTED]\n[REDACTED]\nOK");
}

#[test]
fn normal_flags_references_and_other_tools_are_unchanged() {
    for text in [
        "test result: ok. 123456 passed; 0 failed; 4 ignored; code=123456",
        "status key=123456 code=123456 port=12345 OTP tests: 123456 passed",
        "[ 'account', 'status' ] filled [ 123456, 456789 ]",
        "[{type:'password',id:1},{type:'text',value:'account'}]",
        "const password = process.env.PASSWORD; const pw = '$PASS';",
        "cargo test -p crate; mkdir -pdir; ssh -p22 host",
        "echo mysql -pfoo; mysql -p database -P3306",
        "redis-cli -p 6379 CONFIG GET requirepass",
        "psql -p5432 --password",
        "psql --password example_db -p 5432",
        "mysql --password -h localhost",
        "curl -u alice -H 'Authorization: Bearer $TOKEN' https://example.test:443",
        "MYSQL_PWD=\"${DB_PASSWORD}\" mysql -p$MYSQL_PWD",
        "redis-cli -a vault://redis/password ping",
        "git -p diff; curl --user-agent app",
        "++ pwd\n+ echo ordinary",
        "--password-stdin --password-file file",
    ] {
        assert_eq!(display(text), text);
    }
    let other = json!({"command":"mysql -pfixture123"});
    assert_eq!(display_input("Read", other.clone()), other);
    let mut raw = "{  \"stdout\": \"ordinary\" }\n".to_owned();
    stored(None, Some(&mut raw));
    assert_eq!(raw, "{  \"stdout\": \"ordinary\" }\n");
}

#[test]
fn task_preserves_status_cursors_and_nested_shell_json() {
    let mut task_view = json!({"metadata":{"command":"docker exec db mysql -pfixture123"},"subject":"run fixture123","stdout":"fixture123","stderr":"+ redis-cli -a fixtureABC ping","next_cursor":"untouched","output":json!({"stderr":"+ mysql -pfixtureDEF","exit_code":1}).to_string()});
    task(&mut task_view);
    assert!(!task_view.to_string().contains("fixture"));
    assert_eq!(task_view["next_cursor"], "untouched");
    let nested: Value = serde_json::from_str(task_view["output"].as_str().unwrap()).unwrap();
    assert_eq!(nested["exit_code"], 1);
}

#[test]
fn bash_credentials_legacy_preview_and_xtrace_copies() {
    let mut args = json!({"command":"redis-cli -a fixture123 ping; echo fixture123","description":"test fixture123"}).to_string();
    let mut text =
        "fixture123\n12:requirepass fixture456\n+ curl -H 'Authorization: Bearer fixture789'"
            .to_owned();
    stored(Some(&mut args), Some(&mut text));
    assert!(!args.contains("fixture"));
    assert!(!text.contains("fixture"));
    assert_eq!(text.matches(MASK).count(), 3);
    let mut parts = json!([{"type":"text","text":"{\"password\":\"fixture123\"}"},{"type":"image","data":"opaque"}]);
    result_content(&mut parts);
    assert_eq!(parts[0]["text"], r#"{"password":"[REDACTED]"}"#);
    assert_eq!(parts[1]["data"], "opaque");
}

#[test]
fn file_receipts_mask_duplicate_diff_rows_and_keep_rewind_evidence() {
    let diff = json!({"rows":[{"text":"requirepass fixtureABC"},{"text":"copied fixture123"}],"path":"./fixture123","baseline":{"before":"fixture123","after":"abc"}});
    let result =
        json!({"file_change":diff,"changes":[{"file_change":diff}],"message":"copied fixture123"});
    let mut raw =
        json!({"file_tool_results":[{"tool_name":"ApplyPatch","result":result}]}).to_string();
    let mut input = json!({"command":"MYSQL_PWD=fixture123 mysql"});
    completed(&mut input, &mut raw);
    let value: Value = serde_json::from_str(&raw).unwrap();
    let shown = &value["file_tool_results"][0]["result"];
    assert_eq!(shown["message"], "copied [REDACTED]");
    for change in [&shown["file_change"], &shown["changes"][0]["file_change"]] {
        assert_eq!(change["path"], diff["path"]);
        assert_eq!(change["baseline"], diff["baseline"]);
        assert_eq!(change["rows"][0]["text"], "requirepass [REDACTED]");
        assert_eq!(change["rows"][1]["text"], "copied [REDACTED]");
    }
}

#[test]
fn replay_preserves_native_state_and_masks_both_argument_copies() {
    let input = json!({"command":"MYSQL_PWD='fixture123' mysql"});
    let mut trace = json!({"name":"Bash", "arguments":input.to_string(), "input":input});
    block(&mut trace);
    assert!(!trace.to_string().contains("fixture123"));
    assert_eq!(
        serde_json::from_str::<Value>(trace["arguments"].as_str().unwrap()).unwrap(),
        trace["input"]
    );
    let mut window = json!({"items":[
        {"type":"function_call","name":"Bash","call_id":"a","arguments":input.to_string()},
        {"type":"function_call_output","call_id":"a","output":"+ redis-cli -a fixture123 ping"},
        {"type":"reasoning","encrypted_content":"opaque"},
        {"type":"function_call","name":"Read","call_id":"a","arguments":"{}"},
        {"type":"function_call_output","call_id":"a","output":"password=visible https://example.test/magic-link#sample"}
    ]});
    native(&mut window);
    assert!(!window.to_string().contains("fixture123"));
    assert_eq!(window["items"][2]["encrypted_content"], "opaque");
    assert_eq!(
        window["items"][4]["output"],
        "password=visible https://example.test/magic-link#sample"
    );
}
