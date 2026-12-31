//! Runs one model script in a restricted QuickJS realm against one page.
//!
//! The QuickJS runtime lives on a dedicated thread with its own current-thread
//! Tokio runtime, because QuickJS values are not `Send`. Page operations reach
//! the page through a bounded channel and are executed one at a time, in
//! order, by an executor task in the caller's runtime. When the script ends,
//! throws, times out or is cancelled, queued operations are never sent; an
//! operation already sent that may change the page and whose result the
//! script did not receive makes the whole run `OutcomeUnknown`.

use crate::{may_change_page, ControlledPage, OpError};
use deepseek_code_toolscript::{
    Cancellation, CustomPrelude, ToolCallError, ToolCallHandler, ToolCallRequest, ToolScriptEngine,
    ToolScriptError, ToolScriptLimits,
};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

const PRELUDE: &str = include_str!("prelude.js");

/// Source limit for Browser scripts (ToolScript keeps its own 256 KiB).
pub const MAX_SOURCE_BYTES: usize = 1 << 20;
/// dsb's per-script step limit.
pub const MAX_STEPS: u64 = 200;
/// dsb's VM memory limit.
pub const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// Where the page lives between scripts. `None` after `browserUse.close()`.
pub type PageSlot = Arc<tokio::sync::Mutex<Option<ControlledPage>>>;

#[derive(Debug)]
pub struct ScriptRun {
    pub result: Value,
    pub logs: String,
    pub steps: u64,
    pub closed: bool,
    /// The controller was released but this tab was left open.
    pub detached_target: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ScriptFailure {
    /// The script did not run: invalid input or engine setup.
    #[error("{0}")]
    NotRun(String),
    /// The script ran and failed with a known outcome.
    #[error("{message}")]
    Failed {
        message: String,
        steps: u64,
        logs: String,
        failed_step: Option<Value>,
    },
    /// Something that may change the page was sent and not confirmed.
    #[error("{message}")]
    OutcomeUnknown {
        message: String,
        steps: u64,
        logs: String,
    },
}

impl ScriptFailure {
    /// What is known about the page after this failure, from the executor's
    /// own record of what it sent, never from reading the script:
    ///
    /// - `NOT_RUN`: the script did not start.
    /// - `NOT_DISPATCHED`: the failing action was not sent (element missing,
    ///   ambiguous, hidden, covered, the document changed first, refused).
    ///   Locating again is safe.
    /// - `READ_FAILED`: a read that changes nothing failed.
    /// - `HUMAN_REQUIRED`: the page waits for a person.
    /// - `FAILED`: the action was sent and is known to have failed, or the
    ///   script threw after its last action.
    /// - `OUTCOME_UNKNOWN`: an action may have taken effect. Never repeat it.
    pub fn outcome(&self) -> &'static str {
        const NOT_SENT: &[&str] = &[
            "not_found", "several_matches", "not_visible", "covered", "disabled", "not_editable", "not_focused",
            "page_changed", "invalid_selector", "invalid_argument", "no_page", "timeout", "variable", "not_allowed",
            "sensitive_file", "outside_upload_dir", "file_not_found", "file_too_large", "uploads_off",
            "cross_origin_frame", "blocked_after_unknown", "stale_ref", "unsupported",
        ];
        match self {
            Self::NotRun(_) => "NOT_RUN",
            Self::OutcomeUnknown { .. } => "OUTCOME_UNKNOWN",
            Self::Failed { failed_step: Some(step), .. } => {
                let reason = step["reason"].as_str().unwrap_or_default();
                let method = step["method"].as_str().unwrap_or_default();
                if reason == "human_verification" {
                    "HUMAN_REQUIRED"
                } else if !may_change_page(method) {
                    "READ_FAILED"
                } else if NOT_SENT.contains(&reason) {
                    "NOT_DISPATCHED"
                } else {
                    "FAILED"
                }
            }
            Self::Failed { .. } => "FAILED",
        }
    }
}

struct Request {
    name: String,
    args: Value,
    reply: oneshot::Sender<Result<Value, OpError>>,
}

struct Handler {
    tx: mpsc::Sender<Request>,
}

#[async_trait::async_trait]
impl ToolCallHandler for Handler {
    async fn call(
        &self,
        request: ToolCallRequest,
        _cancel: Cancellation,
    ) -> Result<Value, ToolCallError> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Request {
                name: request.name,
                args: request.args,
                reply,
            })
            .await
            .map_err(|_| ToolCallError::new("closed", "the page executor stopped"))?;
        match answer.await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(ToolCallError::new(error.reason(), error.to_string())),
            Err(_) => Err(ToolCallError::new("closed", "the page executor stopped")),
        }
    }
}

/// What the executor saw, independent of what the script claims.
#[derive(Default)]
struct Ledger {
    steps: u64,
    completed: u64,
    unknown: Option<String>,
    failed_step: Option<Value>,
    closed: bool,
    detached_target: Option<String>,
}

/// Executes requests in order. A page-changing request whose answer could not
/// be delivered, or that ended unknown, stops every later request.
async fn executor(
    slot: PageSlot,
    mut rx: mpsc::Receiver<Request>,
    deadline: Instant,
    ledger: Arc<Mutex<Ledger>>,
) {
    while let Some(request) = rx.recv().await {
        let blocked = ledger.lock().unwrap().unknown.clone();
        if let Some(reason) = blocked {
            let _ = request.reply.send(Err(OpError::NotSent {
                reason: "blocked_after_unknown",
                message: format!("not sent: an earlier step has an unknown outcome ({reason})"),
            }));
            continue;
        }
        ledger.lock().unwrap().steps += 1;
        let budget = deadline.saturating_duration_since(Instant::now());
        let mut guard = slot.lock().await;
        let result = if request.name == "close" {
            if let Some(page) = guard.take() {
                let borrowed = page.borrowed_target();
                page.close().await;
                let mut ledger = ledger.lock().unwrap();
                ledger.closed = borrowed.is_none();
                ledger.detached_target = borrowed;
            }
            Ok(Value::Null)
        } else if request.name == "detach" {
            let target = guard.as_ref().and_then(ControlledPage::target_id);
            match guard.take() {
                Some(page) => match page.detach_page().await {
                    Ok(()) => {
                        ledger.lock().unwrap().detached_target = target;
                        Ok(serde_json::json!({"detached": true}))
                    }
                    Err((page, error)) => {
                        *guard = Some(page);
                        Err(error)
                    }
                },
                None => Err(OpError::NotSent {
                    reason: "no_page",
                    message: "no page is open for this task".into(),
                }),
            }
        } else if request.name == "status" && guard.is_none() {
            // The question is whether a page is open; "no" is an answer.
            Ok(serde_json::json!({"page": null, "note": "No page is open for this task. A call without ensure_page:false opens one."}))
        } else if request.name == "closeTab" {
            match guard.as_mut() {
                Some(page) => match page.close_tab().await {
                    Ok(true) => Ok(serde_json::json!({"closed": "tab"})),
                    Ok(false) => {
                        if let Some(page) = guard.take() {
                            page.close().await;
                        }
                        ledger.lock().unwrap().closed = true;
                        Ok(serde_json::json!({"closed": "page"}))
                    }
                    Err(error) => Err(error),
                },
                None => Err(OpError::NotSent {
                    reason: "no_page",
                    message: "no page is open for this task".into(),
                }),
            }
        } else if budget.is_zero() {
            Err(OpError::NotSent {
                reason: "timeout",
                message: "the script's time budget is used up".into(),
            })
        } else {
            match guard.as_mut() {
                Some(page) => page.run(&request.name, &request.args, budget).await,
                None => Err(OpError::NotSent {
                    reason: "no_page",
                    message: "no page is open for this task".into(),
                }),
            }
        };
        drop(guard);
        let changes = may_change_page(&request.name);
        {
            let mut ledger = ledger.lock().unwrap();
            match &result {
                Err(OpError::OutcomeUnknown(message)) => ledger.unknown = Some(message.clone()),
                Err(error) => {
                    // A protected script can choose its arguments and throw any
                    // text. Keep only executor counters and known operation names.
                    let method = crate::OPERATIONS
                        .iter()
                        .find(|(op, _)| *op == request.name)
                        .map_or("unknown", |(op, _)| *op);
                    ledger.failed_step = Some(serde_json::json!({
                        "method": method, "reason": error.reason(), "failed_step": ledger.steps,
                        "completed_steps": ledger.completed,
                    }));
                }
                Ok(_) => {
                    ledger.completed += 1;
                    // A caught failure followed by a successful action must not
                    // make a later script exception look safe to replay.
                    ledger.failed_step = None;
                }
            }
        }
        // The script stopped listening (ended, threw, timed out or was cancelled)
        // after the step was sent: its effect is not known to the script.
        if request.reply.send(result).is_err() && changes {
            let mut ledger = ledger.lock().unwrap();
            ledger.unknown.get_or_insert_with(|| {
                format!(
                    "{} finished after the script stopped waiting for it",
                    request.name
                )
            });
        }
    }
}

fn limits(timeout: Duration) -> ToolScriptLimits {
    ToolScriptLimits {
        max_source_bytes: MAX_SOURCE_BYTES,
        max_script_args_bytes: 1 << 20,
        max_args_bytes: 1 << 20,
        max_call_result_bytes: 1 << 20,
        max_script_result_bytes: 1 << 20,
        max_log_bytes: 64 * 1024,
        // One page, one action at a time.
        max_concurrent_calls: 1,
        max_pending_calls: 64,
        max_tool_calls: MAX_STEPS,
        execution_timeout: timeout,
        call_timeout: timeout,
        memory_limit_bytes: MEMORY_LIMIT,
        ..ToolScriptLimits::default()
    }
}

/// Runs `code` with `args` against the page in `slot`.
pub async fn run(
    slot: PageSlot,
    code: &str,
    args: Value,
    timeout: Duration,
    cancel: Cancellation,
) -> Result<ScriptRun, ScriptFailure> {
    if code.trim().is_empty() || code.len() > MAX_SOURCE_BYTES {
        return Err(ScriptFailure::NotRun(
            "Expected nonempty code of at most 1 MiB".into(),
        ));
    }
    let deadline = Instant::now() + timeout;
    let (tx, rx) = mpsc::channel(1);
    let ledger = Arc::new(Mutex::new(Ledger::default()));
    let engine = ToolScriptEngine::with_limits(Arc::new(Handler { tx }), limits(timeout))
        .map_err(|e| ScriptFailure::NotRun(e.to_string()))?
        .with_prelude(CustomPrelude {
            name: "browser-prelude.js".into(),
            source: PRELUDE.into(),
        });
    let exec = tokio::spawn(executor(slot, rx, deadline, ledger.clone()));
    let code = code.to_owned();
    let (done, outcome) = oneshot::channel();
    let thread_cancel = cancel.clone();
    // If the caller stops waiting, the script stops too.
    struct CancelOnDrop(Option<Cancellation>);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            if let Some(cancel) = self.0.take() {
                cancel.cancel();
            }
        }
    }
    let mut guard = CancelOnDrop(Some(cancel));
    std::thread::Builder::new()
        .name("browser-script".into())
        .stack_size(16 << 20)
        .spawn(move || {
            let result = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(engine.run(&code, &args, &thread_cancel)),
                Err(error) => Err(ToolScriptError::Engine {
                    message: error.to_string(),
                }),
            };
            let _ = done.send(result);
        })
        .map_err(|e| ScriptFailure::NotRun(format!("cannot start the script thread: {e}")))?;
    let outcome = outcome.await.unwrap_or_else(|_| {
        Err(ToolScriptError::Engine {
            message: "the script thread stopped".into(),
        })
    });
    guard.0 = None;
    // The engine dropped its handler, so the executor ends after any step in flight.
    let _ = exec.await;
    let ledger = std::mem::take(&mut *ledger.lock().unwrap());
    let (logs, result) = match outcome {
        Ok(done) => (done.logs, Ok(done.value)),
        Err(error) => (String::new(), Err(error)),
    };
    if let Some(reason) = ledger.unknown {
        return Err(ScriptFailure::OutcomeUnknown {
            message: format!("A page action was sent and its result is unknown: {reason}. Do not replay; inspect the page first."),
            steps: ledger.steps,
            logs,
        });
    }
    match result {
        Ok(value) => Ok(ScriptRun {
            result: value,
            logs,
            steps: ledger.steps,
            closed: ledger.closed,
            detached_target: ledger.detached_target,
        }),
        Err(error) => Err(ScriptFailure::Failed {
            message: describe(&error),
            steps: ledger.steps,
            logs,
            failed_step: ledger.failed_step,
        }),
    }
}

fn describe(error: &ToolScriptError) -> String {
    match error {
        ToolScriptError::Script {
            message,
            name,
            code,
            ..
        } => match code {
            Some(code) if code == "non_json_value" => format!(
                "{name} [{code}]: {message}. Return JSON data (strings, numbers, booleans, null, arrays or plain objects), not a page, locator or function. Example: return await page.title();"
            ),
            Some(code) => format!("{name} [{code}]: {message}"),
            None => format!("{name}: {message}"),
        },
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn empty() -> PageSlot {
        Arc::new(tokio::sync::Mutex::new(None))
    }

    async fn go(code: &str) -> Result<ScriptRun, ScriptFailure> {
        run(
            empty(),
            code,
            json!({"q": "a\"b\n中"}),
            Duration::from_secs(5),
            Cancellation::new(),
        )
        .await
    }

    #[tokio::test]
    async fn status_without_a_page_is_an_answer() {
        let run = go("return await browserUse.status()").await.unwrap();
        assert!(run.result["page"].is_null() && run.result["note"].as_str().unwrap().contains("No page is open"));
    }

    #[tokio::test]
    async fn returning_page_explains_json_results() {
        let error = go("return page").await.unwrap_err().to_string();
        assert!(error.contains("Return JSON data") && error.contains("page.title()"), "{error}");
    }

    #[tokio::test]
    async fn url_says_where_to_parse_addresses() {
        let error = go("return new URL('https://a.test/b').pathname").await.unwrap_err().to_string();
        assert!(error.contains("page.evaluate"), "{error}");
    }

    #[tokio::test]
    async fn help_topics_match_overview_without_page() {
        let done = go("return [browserUse.help().topics, browserUse.help('topics')]")
            .await
            .unwrap();
        let topics = done.result[1].as_array().unwrap();
        assert!(topics.contains(&json!("signin")));
        for topic in topics {
            assert!(done.result[0]
                .as_str()
                .unwrap()
                .contains(topic.as_str().unwrap()));
        }
        for key in ["unknown", "constructor"] {
            assert!(go(&format!("return browserUse.help('{key}')"))
                .await
                .unwrap_err()
                .to_string()
                .contains("help topics:"));
        }
    }

    #[tokio::test]
    async fn help_args_and_logs_need_no_page() {
        let done = go(
            "console.log('hi', {a: 1}); return {help: browserUse.help(), q: browserUse.args.q};",
        )
        .await
        .unwrap();
        assert_eq!(done.result["help"]["backend"], "native");
        assert_eq!(done.result["q"], "a\"b\n中");
        assert_eq!(done.logs, "hi {\"a\":1}");
        assert_eq!(done.steps, 0);
    }

    #[tokio::test]
    async fn restricted_realm_has_no_host_powers() {
        let done = go(r#"const out = {};
            for (const n of ['tools','require','fs','process','Buffer','setTimeout','fetch','__toolscript_host_call','__toolscript_sleep'])
              out[n] = typeof globalThis[n];
            return out;"#)
            .await
            .unwrap();
        for (name, kind) in done.result.as_object().unwrap() {
            assert_eq!(kind, "undefined", "{name}");
        }
    }

    #[tokio::test]
    async fn unsupported_members_fail_loudly() {
        for code in [
            "page.waitForEvent('popup')",
            "await page.route('**', () => {})",
            "page.frameLocator('iframe').contentDocument()",
            "await expect(page).toBeVisible()",
            "await expect(42).toBeVisible()",
            "context.pages()",
            "await browserUse.clickElementByIndex(1)",
            "await page.screenshot({path: '/etc/x.png'})",
            "await browserUse.close({closeBrowser: true})",
            "page.goto = 1",
        ] {
            let error = go(code).await.unwrap_err();
            assert!(
                matches!(error, ScriptFailure::Failed { .. }),
                "{code}: {error}"
            );
            assert!(!error.to_string().is_empty());
        }
        let error = go("page.waitForEvent('popup')")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("waitForEvent is not supported") && error.contains("browserUse.events"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn page_actions_without_a_page_are_not_sent() {
        let error = go("await page.click('#a')").await.unwrap_err();
        match error {
            ScriptFailure::Failed {
                message,
                failed_step,
                ..
            } => {
                assert!(message.contains("no_page"), "{message}");
                let step = failed_step.unwrap();
                assert_eq!(step["reason"], "no_page");
                assert_eq!(step["failed_step"], 1);
                assert_eq!(step["completed_steps"], 0);
            }
            other => panic!("{other}"),
        }
    }

    #[tokio::test]
    async fn evaluate_rejects_non_json_arguments_before_sending() {
        for code in [
            "await page.evaluate(x => x, () => 1)",
            "await page.evaluate(x => x, undefined)",
            "await page.evaluate(Math.max, 1)",
            "await page.evaluate(42)",
        ] {
            let error = go(code).await.unwrap_err().to_string();
            assert!(error.contains("invalid_argument"), "{code}: {error}");
        }
    }

    #[tokio::test]
    async fn loops_memory_and_cancellation_are_bounded() {
        let started = Instant::now();
        let error = run(
            empty(),
            "while (true) {}",
            json!({}),
            Duration::from_millis(300),
            Cancellation::new(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("time limit"), "{error}");
        let error = go("const a = []; while (true) a.push('x'.repeat(1 << 20));")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("memory"), "{error}");
        let cancel = Cancellation::new();
        let stopper = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            stopper.cancel();
        });
        let error = run(
            empty(),
            "await new Promise(() => {})",
            json!({}),
            Duration::from_secs(30),
            cancel,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("cancelled"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
        // The next script runs normally.
        assert_eq!(go("return 1 + 1").await.unwrap().result, json!(2));
    }

    #[tokio::test]
    async fn source_limit_is_one_mebibyte() {
        let big = format!("return 1;//{}", "x".repeat(MAX_SOURCE_BYTES));
        assert!(matches!(
            go(&big).await.unwrap_err(),
            ScriptFailure::NotRun(_)
        ));
        let fits = format!("return 1;//{}", "x".repeat(300 * 1024));
        assert_eq!(go(&fits).await.unwrap().result, json!(1));
    }
}
