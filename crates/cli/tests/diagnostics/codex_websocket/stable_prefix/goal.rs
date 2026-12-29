use super::*;
use deepseek_code_core::{runtime::RuntimePaths, services::session_goals};

const START: &str = "verify-goal-prefix-123";
const STOP: &str = "No session goal is active";

fn assert_update(rows: &[Value], expected: Option<&str>) {
    let updates: Vec<_> = rows
        .iter()
        .filter(|row| row["role"] == "developer")
        .collect();
    assert_eq!(updates.len(), usize::from(expected.is_some()));
    if let Some(marker) = expected {
        let part = &updates[0]["content"][0];
        assert_eq!(part["type"], "input_text");
        let text = part["text"].as_str().unwrap();
        assert!(text.contains(marker) && text.contains("within existing permissions"));
    }
}

#[tokio::test]
async fn changes_are_developer_deltas_on_one_socket() {
    // Three different reads, so none is held back as a repeated failure.
    let read = |i: usize| call(i, "Browser", json!({"code": format!("return {i}")}));
    let mut session = Session::new(vec![read(0), read(1), read(2), mock::answer()]).await;
    let data = session.root.path().join("data");
    let id = session.id.clone();
    // Change state while the tool is running, before its result is returned.
    (session.endpoint, session.calls) = cdp(move |index| {
        let db = RuntimePaths::new(data.clone())
            .unwrap()
            .open_database()
            .unwrap();
        match index {
            0 => {
                session_goals::set(&db, &id, START).unwrap();
            }
            2 => assert!(session_goals::clear(&db, &id).unwrap()),
            _ => {}
        }
    })
    .await;
    session
        .run("auto", false, "Read the title three times")
        .await;
    let log = session.server.log.lock().unwrap();
    assert_eq!(log.sends.len(), 4);
    let first = &log.sends[0].body;
    assert_eq!(first["input"][0]["role"], "developer");
    assert!(!first["input"].to_string().contains(START));
    for (index, expected) in [Some(START), None, Some(STOP)].into_iter().enumerate() {
        let send = &log.sends[index + 1];
        assert_eq!(send.socket, log.sends[0].socket);
        assert!(send.socket.is_some());
        assert_eq!(send.body["previous_response_id"], format!("resp_{index}"));
        assert!(send.body["tools"] == first["tools"]);
        assert_update(send.body["input"].as_array().unwrap(), expected);
    }
}

#[tokio::test]
async fn resumed_prefix_grows_until_project_instructions_change() {
    let session = Session::new(vec![mock::answer(); 6]).await;
    let rules = session.root.path().join("AGENTS.md");
    fs::write(&rules, "Rule before goal change").unwrap();
    session.run("http", false, "Start").await;
    let db = RuntimePaths::new(session.root.path().join("data"))
        .unwrap()
        .open_database()
        .unwrap();
    session_goals::set(&db, &session.id, START).unwrap();
    session.run("http", true, "Continue").await;
    session.run("http", true, "Check again").await;
    session_goals::set(&db, &session.id, "replacement-goal").unwrap();
    session.run("http", true, "Verify replacement").await;
    assert!(session_goals::clear(&db, &session.id).unwrap());
    session.run("http", true, "Next task").await;
    fs::write(rules, "Rule after goal change").unwrap();
    session.run("http", true, "Read new rules").await;

    let log = session.server.log.lock().unwrap();
    assert_eq!(log.sends.len(), 6);
    let first = &log.sends[0].body;
    assert!(first["input"][0]
        .to_string()
        .contains("Rule before goal change"));
    let mut prefix = first["input"].as_array().unwrap();
    for (i, expected) in [Some(START), None, Some("replacement-goal"), Some(STOP)]
        .into_iter()
        .enumerate()
    {
        let body = &log.sends[i + 1].body;
        assert!(body["tools"] == first["tools"]);
        assert_eq!(body["instructions"], first["instructions"]);
        let input = body["input"].as_array().unwrap();
        assert_update(
            input
                .strip_prefix(prefix.as_slice())
                .expect("prefix changed"),
            expected,
        );
        prefix = input;
    }
    let changed = &log.sends[5].body["input"];
    assert_eq!(changed[0]["role"], "developer");
    assert_eq!(changed.to_string().matches("# Execution Policy").count(), 1);
    assert!(changed[0].to_string().contains("Rule after goal change"));
    assert!(!changed[0].to_string().contains("Rule before goal change"));
}
