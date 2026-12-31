//! AskUserQuestion.
use super::*;

/// How long an approval or a question waits for the person at a terminal.
pub(crate) const ANSWER_WAIT: Duration = Duration::from_secs(300);
/// The IM hub keeps a request open for ten minutes and then answers it itself.
/// The turn has to wait longer, or an answer the chat still accepts is lost.
pub const IM_ANSWER_WAIT: Duration = Duration::from_secs(11 * 60);

/// A cancelled child must not leave an unreachable permission sender behind.
pub(super) struct PermissionWaiterGuard {
    pub(super) waiters: Arc<Mutex<HashMap<String, oneshot::Sender<String>>>>,
    pub(super) request_id: String,
}

impl Drop for PermissionWaiterGuard {
    fn drop(&mut self) {
        crate::native_engine::permission_response::remove_owner(&self.request_id);
        if let Ok(mut waiters) = self.waiters.try_lock() {
            waiters.remove(&self.request_id);
        } else if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let waiters = self.waiters.clone();
            let id = self.request_id.clone();
            runtime.spawn(async move {
                waiters.lock().await.remove(&id);
            });
        }
    }
}

/// The label without its own list number, such as `1. ` or `1、`.
fn without_number(label: &str, number: usize) -> Option<&str> {
    let rest = label.trim_start().strip_prefix(&number.to_string())?;
    let mark = rest.chars().next()?;
    let text = &rest[mark.len_utf8()..];
    // `1.5 GB` and `1:1` are text, not numbering.
    let numbering = matches!(mark, '、' | '．' | '）' | '：')
        || matches!(mark, '.' | ')' | ':') && !text.starts_with(|ch: char| ch.is_ascii_digit());
    let text = text.trim_start();
    (numbering && !text.is_empty()).then_some(text)
}

/// Every frontend numbers the options itself, so labels that a model already
/// numbered in order would show two numbers.
fn strip_option_numbers(options: &mut [Value]) {
    let labels: Option<Vec<String>> = options
        .iter()
        .enumerate()
        .map(|(index, option)| {
            without_number(option["label"].as_str()?, index + 1).map(str::to_owned)
        })
        .collect();
    for (option, label) in options.iter_mut().zip(labels.into_iter().flatten()) {
        option["label"] = json!(label);
    }
}

/// AskUserQuestion takes 1-4 questions; the older single `question` shape is
/// still accepted. Each returned item has the single-question shape frontends render.
pub fn ask_user_questions(input: &Value) -> Result<Vec<Value>> {
    let questions = match input["questions"].as_array() {
        Some(questions) => questions.clone(),
        None if input["question"].is_string() => vec![
            json!({"question":input["question"],"header":input["header"],"options":input["options"],"multiSelect":input["multiSelect"],"description":input["description"]}),
        ],
        None => anyhow::bail!("questions is required"),
    };
    anyhow::ensure!(
        (1..=4).contains(&questions.len()),
        "questions must contain 1-4 questions"
    );
    let mut seen = std::collections::HashSet::new();
    questions
        .into_iter()
        .map(|mut question| {
            let text = question["question"]
                .as_str()
                .filter(|q| !q.trim().is_empty())
                .ok_or_else(|| anyhow!("Each question needs question text"))?
                .to_owned();
            anyhow::ensure!(seen.insert(text), "Question texts must be unique");
            let options = question["options"]
                .as_array()
                .ok_or_else(|| anyhow!("Each question needs options"))?;
            anyhow::ensure!(
                input["questions"].is_null() || (2..=4).contains(&options.len()),
                "Each question needs 2-4 options"
            );
            anyhow::ensure!(
                options.iter().all(|option| option["label"]
                    .as_str()
                    .is_some_and(|label| !label.trim().is_empty())),
                "Each option needs a label"
            );
            if let Some(options) = question["options"].as_array_mut() {
                strip_option_numbers(options);
            }
            if question["multiSelect"].is_null() {
                question["multiSelect"] = json!(false);
            }
            Ok(question)
        })
        .collect()
}

impl ToolLoopExecutor {
    /// Asks each question in turn with the single-question event every frontend
    /// already renders, then reports the answers like the reference CLI.
    pub(super) async fn execute_ask_user_question(
        &mut self,
        tool_input: &Value,
        tool_use_id: &str,
    ) -> (Value, String, bool) {
        let questions = match ask_user_questions(tool_input) {
            Ok(questions) => questions,
            Err(error) => return (tool_input.clone(), format!("Error: {error}"), true),
        };
        let mut answers = serde_json::Map::new();
        for question in questions {
            let text = question["question"].as_str().unwrap_or_default().to_owned();
            if let Some(answer) = tool_input["answers"][&text].as_str() {
                answers.insert(text, json!(answer));
                continue;
            }
            match self.ask_one_question(question, tool_use_id).await {
                Ok(Some(answer)) => {
                    answers.insert(text, json!(answer));
                }
                Ok(None) => {
                    let result = json!({"type":"ask_user_question", "answers":answers,
                        "content":"No one can answer questions in this run. Decide within the task's instructions and state your assumption in the final report.",
                        "requires_user_input":false});
                    return (tool_input.clone(), result.to_string(), false);
                }
                Err(reason) => {
                    let result = json!({"type":"ask_user_question","answers":answers,"content":reason,"is_error":true});
                    return (
                        tool_input.clone(),
                        serde_json::to_string_pretty(&result).unwrap_or_default(),
                        true,
                    );
                }
            }
        }
        let summary = answers
            .iter()
            .map(|(q, a)| format!("\"{q}\"=\"{}\"", a.as_str().unwrap_or_default()))
            .collect::<Vec<_>>()
            .join(", ");
        let content = format!("User has answered your questions: {summary}. You can now continue with the user's answers in mind.");
        let result = json!({"type":"ask_user_question","answers":answers,"content":content,"requires_user_input":false});
        (
            tool_input.clone(),
            serde_json::to_string_pretty(&result).unwrap_or_default(),
            false,
        )
    }

    async fn ask_one_question(
        &mut self,
        question: Value,
        tool_use_id: &str,
    ) -> Result<Option<String>, String> {
        if !self.permission_host_available {
            return Ok(None);
        }
        let request_id = uuid::Uuid::new_v4().to_string();
        let text = question["question"].as_str().unwrap_or_default().to_owned();
        let options: Vec<String> = question["options"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|opt| opt["label"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let (tx, rx) = oneshot::channel::<String>();
        self.answer_waiters
            .lock()
            .await
            .insert(request_id.clone(), tx);
        let _waiter_guard = PermissionWaiterGuard {
            waiters: self.answer_waiters.clone(),
            request_id: request_id.clone(),
        };
        crate::native_engine::permission_response::register_owner(
            &request_id,
            self.conv_id.as_deref().unwrap_or_default(),
            tool_use_id,
            "question",
            question.clone(),
            None,
            None,
            None,
        );
        let _ = self
            .event_tx
            .send(EngineEvent::AskUser {
                request_id: request_id.clone(),
                tool_use_id: tool_use_id.to_owned(),
                tool_input: question,
                question: text,
                options,
            })
            .await;
        match self.wait_for_user_answer(rx).await {
            Ok(answer) => Ok(answer.ok()),
            Err(_) => {
                self.answer_waiters.lock().await.remove(&request_id);
                Err(format!("User response timed out ({}s)", self.answer_wait.as_secs()))
            }
        }
    }

    pub(super) async fn wait_for_user_answer(
        &self,
        receiver: oneshot::Receiver<String>,
    ) -> std::result::Result<
        std::result::Result<String, oneshot::error::RecvError>,
        tokio::time::error::Elapsed,
    > {
        // A supervised worker owns a durable pending mailbox. Expiring only the
        // engine waiter leaves that mailbox presenting an approval that no longer
        // exists. Cancellation/shutdown aborts the owning turn and drops receiver;
        // channel closure still resolves immediately without executing the tool.
        if self.durable_user_input {
            Ok(receiver.await)
        } else {
            timeout(self.answer_wait, receiver).await
        }
    }
}

#[cfg(test)]
#[test]
fn options_the_model_numbered_are_shown_with_one_number() {
    let labels = |labels: &[&str]| -> Vec<String> {
        let options: Vec<Value> = labels.iter().map(|label| json!({"label":label})).collect();
        ask_user_questions(&json!({"question":"Q?","options":options})).unwrap()[0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["label"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(labels(&["1. 现在发布（推荐）", "2. 暂不发布"]), ["现在发布（推荐）", "暂不发布"]);
    assert_eq!(labels(&["1、甲", "2）乙", "3) C"]), ["甲", "乙", "C"]);
    // Text that only looks like numbering, or numbers that are the answer.
    for kept in [
        &["1.5 GB", "2.5 GB"][..],
        &["1:1", "2:1"],
        &["1", "2"],
        &["2. second", "1. first"],
        &["1. numbered", "plain"],
        &["1 day", "2 days"],
    ] {
        assert_eq!(labels(kept), kept);
    }
}

#[test]
fn ask_user_questions_accept_the_reference_and_legacy_shapes() {
    let option = |label: &str| json!({"label":label,"description":"d"});
    let questions = ask_user_questions(&json!({"questions":[
        {"question":"Which DB?","header":"DB","options":[option("SQLite"),option("Postgres")],"multiSelect":false},
        {"question":"Which features?","header":"Features","options":[option("A"),option("B")],"multiSelect":true}]})).unwrap();
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[1]["multiSelect"], true);
    let legacy =
        ask_user_questions(&json!({"question":"Proceed?","options":[option("Yes")]})).unwrap();
    assert_eq!(legacy[0]["question"], "Proceed?");
    assert_eq!(legacy[0]["multiSelect"], false);
    for invalid in [
        json!({"questions":[]}),
        json!({"questions":[{"question":"Q?","options":[option("only")]}]}),
        json!({"questions":[{"question":"Q?","options":[option("A"),option("B")]},{"question":"Q?","options":[option("A"),option("B")]}]}),
    ] {
        assert!(ask_user_questions(&invalid).is_err(), "{invalid}");
    }
}
