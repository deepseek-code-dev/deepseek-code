//! Exercise SendMessage through a real parent, supervisor and child. The first
//! completion notification, not a timer, triggers the follow-up.
use super::*;
use deepseek_code_core::services::background_sessions as jobs;
#[path = "../../support/tool_loading.rs"]
mod tool_loading;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scenario {
    FollowUp,
    Failed,
    TwoMessages,
    Fork,
    Cancel,
    Shells,
}

fn receipt(messages: &[Value], id: &str) -> Option<Value> {
    let message = messages
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == id)?;
    let text = message["content"].as_str()?;
    Some(serde_json::from_str(text).unwrap_or_else(|_| json!(text)))
}

fn user_text(messages: &[Value]) -> String {
    messages
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| m["content"].to_string())
        .collect()
}

pub(super) async fn respond(scenario: Scenario, messages: &[Value]) -> axum::response::Response {
    let users = user_text(messages);
    if scenario == Scenario::Shells {
        if users.contains("ORIGINAL_CHILD_DIRECTIVE") {
            for id in ["first", "second"] {
                if receipt(messages, id).is_none() {
                    return tool_call(
                        id,
                        "Bash",
                        json!({
                            "command":format!("while [ ! -f release ]; do sleep 0.1; done; echo {id}_OUTPUT"),
                            "run_in_background":true, "timeout":15000
                        }),
                    );
                }
            }
            let report = match users.matches("<task-notification>").count() {
                0 => "SHELLS_STARTED",
                1 => "ONE_FINISHED",
                _ => "BOTH_FINISHED",
            };
            return chat_stream(json!({"content":report}), "stop");
        }
        if receipt(messages, "start-agent").is_some() {
            return chat_stream(json!({"content":"parent"}), "stop");
        }
        return tool_call(
            "start-agent",
            "Agent",
            json!({
                "description":"shell fixture", "prompt":"ORIGINAL_CHILD_DIRECTIVE",
                "subagent_type":"general", "run_in_background":true
            }),
        );
    }
    if users.contains("ORIGINAL_CHILD_DIRECTIVE") {
        let resumed = users.contains("FIRST_FOLLOW_UP");
        if scenario == Scenario::Failed && !resumed {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(json!({"error":{"message":"fixture rejected the first request"}})),
            )
                .into_response();
        }
        if scenario == Scenario::Cancel && resumed {
            // Keep the second job alive until the parent stops it by its new ID.
            std::future::pending::<()>().await;
        }
        let answer = if resumed {
            "SECOND_REPORT"
        } else {
            "FIRST_REPORT"
        };
        return chat_stream(json!({"content":answer}), "stop");
    }
    if let Some(sent) = receipt(messages, "send-one") {
        if scenario == Scenario::Cancel && receipt(messages, "after-stop").is_none() {
            if receipt(messages, "stop-agent").is_none() {
                return tool_call(
                    "stop-agent",
                    "TaskStop",
                    json!({"task_id":sent["agent_id"]}),
                );
            }
            if users.matches("<task-notification>").count() == 2 {
                // An old job alias must not bypass the latest cancellation.
                let original = receipt(messages, "start-agent").unwrap();
                return tool_call(
                    "after-stop",
                    "SendMessage",
                    json!({
                        "to":original["agent_id"], "message":"AFTER_STOP"
                    }),
                );
            }
        }
        return chat_stream(json!({"content":"sent"}), "stop");
    }
    if let Some(child) = between(&users, "STRANGER[", "]") {
        return tool_call(
            "send-one",
            "SendMessage",
            json!({"to":child,"message":"unrelated session"}),
        );
    }
    let Some(agent) = receipt(messages, "start-agent") else {
        let mut input = json!({
            "description":"continue fixture", "prompt":"ORIGINAL_CHILD_DIRECTIVE",
            "subagent_type":if scenario == Scenario::Fork {"fork"} else {"explore"},
            "effort":"high", "run_in_background":true
        });
        if scenario == Scenario::TwoMessages {
            input["isolation"] = json!("worktree");
            input["model"] = json!("fixture-child");
        }
        return tool_call("start-agent", "Agent", input);
    };
    if users.contains("<task-notification>") {
        let input = json!({"to":agent["session_id"],"message":"FIRST_FOLLOW_UP"});
        if scenario == Scenario::TwoMessages {
            let second = json!({"to":agent["agent_id"],"message":"SECOND_FOLLOW_UP"});
            return chat_stream(
                json!({"tool_calls":[
                    {"index":0,"id":"send-one","type":"function","function":{"name":"SendMessage","arguments":input.to_string()}},
                    {"index":1,"id":"send-two","type":"function","function":{"name":"SendMessage","arguments":second.to_string()}}
                ]}),
                "tool_calls",
            );
        }
        return tool_call("send-one", "SendMessage", input);
    }
    chat_stream(json!({"content":"waiting for notification"}), "stop")
}

async fn turn(data: &Path, project: &Path, url: &str, session: &str, prompt: &str) {
    let mut cli = command(data, project, url);
    cli.args([
        "--print",
        "--output-format",
        "stream-json",
        "--session-id",
        session,
        prompt,
    ]);
    let output = tokio::time::timeout(Duration::from_secs(45), cli.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn exercise(scenario: Scenario) {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let parent = uuid::Uuid::new_v4().to_string();
    if scenario == Scenario::TwoMessages {
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(temp.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-b", "main"]);
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ]);
    }
    write_settings(&data);
    tool_loading::enable(&data, &["Agent", "SendMessage", "TaskStop"]);
    let (url, fixture, task) = server(Script::Agent(scenario)).await;
    turn(&data, temp.path(), &url, &parent, "start fixture").await;
    let requests = fixture.requests.lock().unwrap().clone();
    let messages: Vec<_> = requests
        .iter()
        .filter(|r| r["stream"] == true)
        .map(|r| r["messages"].as_array().unwrap().as_slice())
        .collect();
    let parent_messages = messages
        .iter()
        .rev()
        .find(|m| receipt(m, "start-agent").is_some())
        .unwrap();
    let agent = receipt(parent_messages, "start-agent").unwrap();
    let child = agent["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{agent}"));
    let sent =
        receipt(parent_messages, "send-one").unwrap_or_else(|| panic!("no send after {agent}"));
    let runs = jobs::owned_jobs(&data, &parent)
        .unwrap()
        .into_iter()
        .filter(|j| !j.foreground)
        .collect::<Vec<_>>();
    let context = deepseek_code_core::services::session_messages::context(&data).unwrap();
    let mail =
        deepseek_code_core::services::session_messages::inbox(&context, child, false).unwrap();
    assert_eq!(sent["delivery"], "resumed_in_background", "{sent}");
    assert_eq!(sent["status"], "running");
    assert_eq!(sent["session_id"], child);
    assert_eq!(sent["note"], agent["message"]);
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!(sent["agent_id"], runs[1].id);
    assert_ne!(sent["agent_id"], agent["agent_id"]);
    let snapshot = deepseek_code_core::tools::tasks::execute_for_session_async(
        "TaskGet",
        json!({"task_id":sent["agent_id"], "block":true}),
        &data,
        &parent,
    )
    .await
    .unwrap();
    assert_eq!(snapshot["task_id"], sent["agent_id"]);
    assert_eq!(snapshot["status"], runs[1].status);
    if scenario == Scenario::Cancel {
        assert_eq!(runs[0].status, "completed");
        assert_eq!(runs[1].status, "cancelled");
        let after = receipt(parent_messages, "after-stop").unwrap();
        assert_eq!(after["delivery"], "next_resume", "{after}");
        assert!(mail
            .iter()
            .any(|m| m.content == "AFTER_STOP" && m.state == "queued"));
    } else {
        assert!(snapshot["stdout"]
            .as_str()
            .unwrap()
            .contains("SECOND_REPORT"));
        assert!(mail.iter().all(|m| m.state == "context_committed"));
        assert_eq!(
            mail.len(),
            if scenario == Scenario::TwoMessages {
                2
            } else {
                1
            }
        );
        let listed =
            deepseek_code_core::tools::agent_messages::list_agents(&context, &parent).unwrap();
        let rows = listed["agents"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["agent_id"], sent["agent_id"]);
        let original = jobs::launch_of(&data, &runs[0].id).unwrap().unwrap();
        let follow_up = jobs::launch_of(&data, &runs[1].id).unwrap().unwrap();
        assert_eq!(original.cwd, follow_up.cwd);
        assert!(follow_up
            .arguments
            .windows(2)
            .any(|pair| pair == ["--effort", "high"]));
        let binding = context.db.background_agent(&runs[1].id).unwrap().unwrap();
        assert_eq!(
            binding["agent_type"],
            if scenario == Scenario::Fork {
                "fork"
            } else {
                "explore"
            }
        );
        let notices = user_text(parent_messages);
        assert_eq!(
            runs[0].status,
            if scenario == Scenario::Failed {
                "failed"
            } else {
                "completed"
            }
        );
        assert_eq!(runs[1].status, "completed");
        for run in &runs {
            assert_eq!(run.session_id, child);
            assert_eq!(
                notices
                    .matches(&format!("<task-id>{}</task-id>", run.id))
                    .count(),
                1
            );
        }
        assert!(notices.contains("SECOND_REPORT"));
        let resumed = messages
            .iter()
            .rev()
            .find(|m| user_text(m).contains("FIRST_FOLLOW_UP"))
            .unwrap();
        assert!(user_text(resumed).contains("ORIGINAL_CHILD_DIRECTIVE"));
        if scenario != Scenario::Failed {
            assert!(resumed
                .iter()
                .any(|m| m["role"] == "assistant" && m["content"] == "FIRST_REPORT"));
        }
        assert_eq!(
            json!(resumed)
                .to_string()
                .matches("FIRST_FOLLOW_UP")
                .count(),
            1
        );
        if scenario == Scenario::TwoMessages {
            assert_ne!(follow_up.cwd, temp.path().canonicalize().unwrap());
            assert!(follow_up
                .arguments
                .windows(2)
                .any(|pair| pair == ["--model", "fixture-child"]));
            assert_eq!(
                json!(resumed)
                    .to_string()
                    .matches("SECOND_FOLLOW_UP")
                    .count(),
                1
            );
            assert_ne!(
                receipt(parent_messages, "send-two").unwrap()["delivery"],
                "resumed_in_background"
            );
        }
        if scenario == Scenario::FollowUp {
            let stranger = uuid::Uuid::new_v4().to_string();
            turn(
                &data,
                temp.path(),
                &url,
                &stranger,
                &format!("STRANGER[{child}]"),
            )
            .await;
            let requests = fixture.requests.lock().unwrap();
            let result = requests
                .iter()
                .rev()
                .find_map(|r| receipt(r["messages"].as_array()?, "send-one"))
                .unwrap();
            assert_eq!(result["delivery"], "next_resume", "{result}");
            assert_eq!(
                jobs::executing_in(&data, child)
                    .unwrap()
                    .iter()
                    .filter(|j| !j.foreground)
                    .count(),
                2
            );
        }
    }
    assert!(sent["message"].get("content").is_none(), "{sent}");
    task.abort();
}

#[tokio::test]
async fn finished_background_child_continues_once_only_for_its_parent() {
    exercise(Scenario::FollowUp).await;
}

#[tokio::test]
async fn failed_background_child_can_continue() {
    exercise(Scenario::Failed).await;
}

#[tokio::test]
async fn two_quick_messages_share_one_background_run() {
    exercise(Scenario::TwoMessages).await;
}

#[tokio::test]
async fn finished_fork_resumes_without_branching_again() {
    exercise(Scenario::Fork).await;
}

#[tokio::test]
async fn cancelled_background_child_stays_stopped() {
    exercise(Scenario::Cancel).await;
}

async fn exercise_child_shells(cancel: bool) {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let parent = uuid::Uuid::new_v4().to_string();
    write_settings(&data);
    tool_loading::enable(&data, &["Agent"]);
    let (url, fixture, task) = server(Script::Agent(Scenario::Shells)).await;
    // Both commands must still be running when the child ends its first turn.
    let release = async {
        loop {
            if let Some(job) = jobs::owned_jobs(&data, &parent)
                .unwrap()
                .into_iter()
                .find(|j| !j.foreground)
            {
                let (stdout, _) = jobs::output(&data, &job.id).unwrap();
                if results(stdout.as_bytes())
                    .iter()
                    .any(|r| r["result"] == "SHELLS_STARTED")
                {
                    if cancel {
                        jobs::cancel(&data, &job.id).unwrap();
                    } else {
                        std::fs::write(temp.path().join("release"), []).unwrap();
                    }
                    break;
                }
                assert!(job.finished_ms.is_none(), "{job:?}");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let (_, released) = tokio::join!(
        turn(&data, temp.path(), &url, &parent, "start fixture"),
        tokio::time::timeout(Duration::from_secs(20), release)
    );
    released.expect("child did not report starting both shells");
    task.abort();
    let requests = fixture.requests.lock().unwrap();
    let mut messages = requests
        .iter()
        .rev()
        .filter(|r| r["stream"] == true)
        .map(|r| r["messages"].as_array().unwrap());
    let notices = user_text(messages.next().unwrap());
    assert_eq!(notices.matches("<task-notification>").count(), 1);
    let child = messages.find(|m| receipt(m, "second").is_some()).unwrap();
    let users = user_text(child);
    let runs = jobs::owned_jobs(&data, &parent).unwrap();
    let job = runs.iter().find(|job| !job.foreground).unwrap();
    if cancel {
        assert_eq!(job.status, "cancelled");
        assert_eq!(job.exit_code, Some(0), "supervisor had to kill the child");
        assert!(!users.contains("<task-notification>"));
        return;
    }
    assert_eq!(job.status, "completed");
    assert!(notices.contains("BOTH_FINISHED"), "{notices}");
    assert!(!notices.contains("SHELLS_STARTED"));
    assert_eq!(users.matches("<task-notification>").count(), 2);
    for id in ["first", "second"] {
        let shell = receipt(child, id).unwrap();
        let task_id = shell["task_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{shell}"));
        let tag = format!("<task-id>{task_id}</task-id>");
        assert_eq!(users.matches(&tag).count(), 1);
        let log = shell["stdout_file"].as_str().unwrap();
        assert_eq!(
            std::fs::read_to_string(log).unwrap().trim(),
            format!("{id}_OUTPUT")
        );
    }
}

#[tokio::test]
async fn background_child_wakes_for_both_shells_before_reporting_to_parent() {
    exercise_child_shells(false).await;
}

#[tokio::test]
async fn background_child_cancelled_while_waiting_for_shells_exits_cooperatively() {
    exercise_child_shells(true).await;
}
