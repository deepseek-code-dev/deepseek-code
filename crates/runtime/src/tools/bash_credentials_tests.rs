use super::*;
use serde_json::json;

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
