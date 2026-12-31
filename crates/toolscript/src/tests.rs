//! Real-QuickJS tests for the bounded ToolScript foundation.
//!
//! These tests deliberately use fake host callbacks. They prove the embedded
//! engine, boundary validation, limits, interruption, cancellation, and the
//! drop contract. They do not prove executor permissions, hooks, history, or a
//! model-visible tool.

use super::*;
use serde_json::json;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

#[derive(Clone, Debug)]
struct Record {
    call_id: u64,
    name: String,
    args: Value,
}

enum Mode {
    Echo,
    Fixed(Value),
    Error {
        code: &'static str,
        message: &'static str,
    },
    HangOnSlow {
        started: Arc<AtomicBool>,
        dropped: Arc<AtomicBool>,
        effect: Arc<AtomicUsize>,
    },
}

struct RecordingHandler {
    mode: Mode,
    delay: Duration,
    records: Mutex<Vec<Record>>,
    active: AtomicUsize,
    peak: AtomicUsize,
}

impl RecordingHandler {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            delay: Duration::ZERO,
            records: Mutex::new(Vec::new()),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        }
    }

    fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    fn records(&self) -> Vec<Record> {
        self.records.lock().unwrap().clone()
    }
}

struct ActiveCounter<'a>(&'a AtomicUsize);

impl Drop for ActiveCounter<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl ToolCallHandler for RecordingHandler {
    async fn call(
        &self,
        request: ToolCallRequest,
        cancellation: Cancellation,
    ) -> Result<Value, ToolCallError> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        let _active = ActiveCounter(&self.active);
        self.records.lock().unwrap().push(Record {
            call_id: request.call_id,
            name: request.name.clone(),
            args: request.args.clone(),
        });
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        match &self.mode {
            Mode::Echo => Ok(request.args),
            Mode::Fixed(value) => Ok(value.clone()),
            Mode::Error { code, message } => Err(ToolCallError::new(*code, *message)),
            Mode::HangOnSlow {
                started,
                dropped,
                effect,
            } => {
                if request.name != "Slow" {
                    return Ok(request.args);
                }
                started.store(true, Ordering::SeqCst);
                let _dropped = DropFlag(dropped.clone());
                tokio::select! {
                    _ = cancellation.cancelled() => {
                        Err(ToolCallError::new("cancelled", "cancelled in fixture"))
                    }
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {
                        effect.fetch_add(1, Ordering::SeqCst);
                        Ok(json!({"late": true}))
                    }
                }
            }
        }
    }
}

fn build_engine(
    handler: Arc<RecordingHandler>,
    limits: ToolScriptLimits,
) -> (ToolScriptEngine, Arc<RecordingHandler>) {
    let engine = ToolScriptEngine::with_limits(handler.clone(), limits).unwrap();
    (engine, handler)
}

fn default_limits() -> ToolScriptLimits {
    let mut limits = ToolScriptLimits::default();
    // Keep tests independent of the production 5-minute budget.
    limits.execution_timeout = Duration::from_secs(10);
    limits.call_timeout = Duration::from_secs(5);
    limits
}

#[test]
fn real_quickjs_runs_sequential_calls_with_conditions_and_transforms() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        const values = [];
        for (const i of [1, 2, 3]) {
            const reply = await tools.call("Echo", { i });
            values.push(reply.i * 2);
        }
        const mapped = values.map((value) => value + 1).filter((value) => value > 3);
        return {
            values,
            mapped,
            branch: values.length === 3 ? "three" : "other",
            seed: args.seed,
        };
    "#;

    let outcome = block_on(engine.run(source, &json!({"seed": 7}), &Cancellation::new()))
        .expect("script should succeed");

    assert_eq!(
        outcome.value,
        json!({"values": [2, 4, 6], "mapped": [5, 7], "branch": "three", "seed": 7})
    );
    assert_eq!(outcome.calls_started, 3);
    assert_eq!(outcome.calls_succeeded, 3);
    assert_eq!(outcome.peak_concurrency, 1);
    assert_eq!(outcome.abandoned_calls, 0);

    let records = handler.records();
    let indexes: Vec<u64> = records
        .iter()
        .map(|record| record.args["i"].as_u64().unwrap())
        .collect();
    assert_eq!(indexes, vec![1, 2, 3]);
    let call_ids: Vec<u64> = records.iter().map(|record| record.call_id).collect();
    assert_eq!(call_ids, vec![1, 2, 3]);
}

#[test]
fn shortcuts_forward_native_arguments_and_count_each_call_once() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        await tools.bash('pwd', {cwd:'src'});
        await tools.read('a', {limit:2});
        await tools.write('a', 'hello');
        await tools.edit('a', 'hello', '');
        await tools.lsp({operation:'hover', filePath:'a', line:1, character:2});
        await tools.glob('*.rs');
        await tools.grep({searches:[{pattern:'test'}]});
        await tools.apply_patch('patch1');
        await tools.apply_path({patch:'patch2'});
        await tools.mcp('server', 'tool', {a:1});
        await tools.mcp('mcp__server__tool', {a:2});
        await tools.agent({description:'inspect', prompt:'review it'});
        await tools.todo_read();
        await tools.web_search('test');
        return [tools.apply_path === tools.apply_patch, await tools.task_get('abc')];
    "#;
    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap();
    assert_eq!(outcome.value, json!([true, {"task_id":"abc"}]));
    let expected = [
        ("Bash", json!({"command":"pwd","cwd":"src"})),
        ("Read", json!({"file_path":"a","limit":2})),
        ("Write", json!({"file_path":"a","content":"hello"})),
        (
            "Edit",
            json!({"file_path":"a","old_string":"hello","new_string":""}),
        ),
        (
            "LSP",
            json!({"operation":"hover","filePath":"a","line":1,"character":2}),
        ),
        ("Glob", json!({"pattern":"*.rs"})),
        ("Grep", json!({"searches":[{"pattern":"test"}]})),
        ("ApplyPatch", json!({"patch":"patch1"})),
        ("ApplyPatch", json!({"patch":"patch2"})),
        ("mcp__server__tool", json!({"a":1})),
        ("mcp__server__tool", json!({"a":2})),
        (
            "Agent",
            json!({"description":"inspect","prompt":"review it"}),
        ),
        ("TodoRead", json!({})),
        ("WebSearch", json!({"query":"test"})),
        ("TaskGet", json!({"task_id":"abc"})),
    ];
    let records = handler.records();
    assert_eq!(outcome.calls_started, expected.len() as u64);
    assert_eq!(outcome.calls_succeeded, outcome.calls_started);
    assert_eq!(records.len(), expected.len());
    for (record, (name, args)) in records.iter().zip(expected) {
        assert_eq!(record.name, name);
        assert_eq!(record.args, args);
    }
}

#[test]
fn bash_commands_forward_options_and_preserve_object_form() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        const commands = [{command:'pwd'}, {command:'ls',cwd:'src'}];
        await tools.bash(commands, {timeout:1000});
        await tools.bash({commands,timeout:1000});
    "#;
    block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap();
    let records = handler.records();
    assert_eq!(records.len(), 2);
    for record in records {
        assert_eq!(record.name, "Bash");
        assert_eq!(
            record.args,
            json!({"commands":[{"command":"pwd"},{"command":"ls","cwd":"src"}],"timeout":1000})
        );
    }
}

#[test]
fn buffer_base64_is_forgiving_but_atob_rejects_junk() {
    let (engine, _) = build_engine(Arc::new(RecordingHandler::new(Mode::Echo)), default_limits());
    let source = r#"
        let rejected = false;
        try { atob('Y!Q=='); } catch (_) { rejected = true; }
        return [rejected, ...['Y!Q', 'YWJjZ', 'YQ=abc', '-_', 'Z'].map(s => Buffer.from(s, 'base64').toString('hex'))];
    "#;
    let out = block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap();
    assert_eq!(out.value, json!([true,"61","616263","61","fb",""]));
}

#[test]
fn ssh_shortcuts_forward_options_and_decode_results() {
    let response = json!({"exit_code":0,"stdout":"ok","stderr":"","stdout_truncated":true,"stderr_truncated":false});
    let handler = Arc::new(RecordingHandler::new(Mode::Fixed(json!(response.to_string()))));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        return [await tools.ssh('fixture','cat',{stdin_file:'x'}),
                await tools.ssh({name:'fixture',command:'cat',stdin_file:'x'})];
    "#;
    let out = block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap();
    assert_eq!(out.value, json!([response, response]));
    let records = handler.records();
    assert_eq!(records.len(), 2);
    for record in records {
        assert_eq!(record.name, "SSH");
        assert_eq!(record.args, json!({"name":"fixture","command":"cat","stdin_file":"x"}));
    }
}

#[test]
fn shortcuts_discover_and_forward_deferred_tools() {
    let (engine, handler) = build_engine(
        Arc::new(RecordingHandler::new(Mode::Echo)),
        default_limits(),
    );
    let source = r#"
        await tools.list();
        await tools.has('SQLite');
        await tools.schema('SQLite');
        await tools.context_search('needle');
        await tools.sqlite('select 1', {path:'test.db'});
        await tools.task_create('test');
        await tools.task_update('abc', {status:'completed'});
        for (const name of ['notebook_edit','ocr_image','mysql','postgres','ssh','github',
                            'browser','send_message','list_agents','brief']) {
            await tools[name]({fixture:true});
        }
    "#;
    block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap();
    let records = handler.records();
    assert_eq!(records[0].args, json!({"operation":"list"}));
    assert_eq!(records[1].args, json!({"operation":"has","name":"SQLite"}));
    assert_eq!(
        records[2].args,
        json!({"operation":"schema","name":"SQLite"})
    );
    assert_eq!(records[3].args, json!({"query":"needle"}));
    assert_eq!(records[4].args, json!({"sql":"select 1","path":"test.db"}));
    assert_eq!(records[5].args, json!({"subject":"test"}));
    assert_eq!(records[6].args, json!({"id":"abc","status":"completed"}));
    assert_eq!(
        records
            .iter()
            .skip(7)
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        [
            "NotebookEdit",
            "OcrImage",
            "MySQL",
            "Postgres",
            "SSH",
            "GitHub",
            "Browser",
            "SendMessage",
            "ListAgents",
            "brief"
        ]
    );
    assert!(records
        .iter()
        .skip(7)
        .all(|r| r.args == json!({"fixture":true})));
}

#[test]
fn shortcuts_decode_json_without_changing_raw_calls_or_plain_text() {
    for (raw, decoded) in [
        (r#"{"content":[1,2]}"#, json!({"content":[1,2]})),
        ("plain output\n", json!("plain output\n")),
    ] {
        let handler = Arc::new(RecordingHandler::new(Mode::Fixed(json!(raw))));
        let (engine, _) = build_engine(handler, default_limits());
        let source = r#"
            return await Promise.all([tools.read('x'), tools.call('Read', {file_path:'x'})]);
        "#;
        let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap();
        assert_eq!(outcome.value, json!([decoded, raw]));
    }
}

#[test]
fn shortcuts_preserve_host_errors_and_reject_non_mcp_names() {
    let handler = Arc::new(RecordingHandler::new(Mode::Error {
        code: "permission_denied",
        message: "denied",
    }));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        const errors = [];
        try { await tools.mcp('Bash', {}); } catch (e) { errors.push(e.code); }
        try { await tools.agent({prompt:'test'}); }
        catch (e) { errors.push(e.code, e.message, e.tool, e.callId); }
        return errors;
    "#;
    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap();
    assert_eq!(
        outcome.value,
        json!([
            "invalid_tool_name",
            "permission_denied",
            "denied",
            "Agent",
            1
        ])
    );
    assert_eq!(outcome.calls_failed, 1);
    assert_eq!(handler.records().len(), 1);
}

#[test]
fn promise_all_preserves_result_order_and_bounds_peak_concurrency() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo).with_delay(Duration::from_millis(20)));
    let mut limits = default_limits();
    limits.max_concurrent_calls = 2;
    limits.max_pending_calls = 8;
    let (engine, handler) = build_engine(handler, limits);
    let source = r#"
        const replies = await Promise.all(
            [0, 1, 2, 3, 4, 5].map((i) => tools.call("Echo", { i }))
        );
        return replies.map((reply) => reply.i);
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("script should succeed");

    assert_eq!(outcome.value, json!([0, 1, 2, 3, 4, 5]));
    assert_eq!(outcome.calls_started, 6);
    assert_eq!(outcome.calls_succeeded, 6);
    assert_eq!(outcome.peak_concurrency, 2);
    assert_eq!(handler.peak.load(Ordering::SeqCst), 2);
    assert_eq!(handler.records().len(), 6);
}

#[test]
fn caught_tool_errors_keep_code_tool_and_call_id() {
    let handler = Arc::new(RecordingHandler::new(Mode::Error {
        code: "permission_denied",
        message: "fixture denied the call",
    }));
    let (engine, _handler) = build_engine(handler, default_limits());
    let source = r#"
        try {
            await tools.call("Bash", { command: "true" });
            return { unexpected: true };
        } catch (error) {
            return {
                code: error.code,
                tool: error.tool,
                callId: error.callId,
                name: error.name,
                message: error.message,
            };
        }
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("script should catch the tool error");

    assert_eq!(
        outcome.value,
        json!({
            "code": "permission_denied",
            "tool": "Bash",
            "callId": 1,
            "name": "ToolScriptError",
            "message": "fixture denied the call",
        })
    );
    assert_eq!(outcome.calls_failed, 1);
}

#[test]
fn uncaught_tool_error_is_reported_without_hiding_the_failure() {
    let handler = Arc::new(RecordingHandler::new(Mode::Error {
        code: "permission_denied",
        message: "fixture denied the call",
    }));
    let (engine, _handler) = build_engine(handler, default_limits());
    let source = r#"await tools.call("Edit", { path: "secret.txt" }); return "unreachable";"#;

    let error = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect_err("the tool error must escape the script");

    match error {
        ToolScriptError::Script {
            code,
            tool,
            call_id,
            message,
            ..
        } => {
            assert_eq!(code.as_deref(), Some("permission_denied"));
            assert_eq!(tool.as_deref(), Some("Edit"));
            assert_eq!(call_id, Some(1));
            assert!(message.contains("fixture denied the call"));
        }
        other => panic!("expected a structured script error, got {other:?}"),
    }
}

#[test]
fn script_throw_is_a_structured_javascript_error() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, _handler) = build_engine(handler, default_limits());
    let source = r#"throw new Error("fixture boom");"#;

    let error = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect_err("the throw must fail the run");

    match error {
        ToolScriptError::Script {
            name,
            message,
            stack,
            code,
            tool,
            call_id,
        } => {
            assert_eq!(name, "Error");
            assert_eq!(message, "fixture boom");
            let stack = stack.expect("a JavaScript stack should be present");
            assert!(!stack.is_empty());
            assert!(stack.len() <= 4096);
            assert_eq!(code, None);
            assert_eq!(tool, None);
            assert_eq!(call_id, None);
        }
        other => panic!("expected a structured script error, got {other:?}"),
    }
}

#[test]
fn non_json_arguments_are_rejected_before_the_host_callback() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        const makers = [
            () => undefined,
            () => ({ missing: undefined }),
            () => ({ list: [undefined] }),
            () => ({ fn: function () {} }),
            () => ({ big: 1n }),
            () => ({ number: NaN }),
            () => { const value = {}; value.self = value; return value; },
            () => new Date(0),
        ];
        const codes = [];
        for (const make of makers) {
            try {
                await tools.call("Echo", make());
                codes.push("accepted");
            } catch (error) {
                codes.push(error.code);
            }
        }
        return codes;
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("the script itself should succeed");

    assert_eq!(
        outcome.value,
        json!([
            "non_json_value",
            "non_json_value",
            "non_json_value",
            "non_json_value",
            "non_json_value",
            "invalid_number",
            "cyclic_value",
            "non_json_value",
        ])
    );
    assert_eq!(handler.records().len(), 0);
    assert_eq!(outcome.calls_started, 0);
}

#[test]
fn only_script_results_normalize_undefined() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, _) = build_engine(handler, default_limits());
    let source = r#"
        return { missing: undefined, keep: null, nested: [undefined, { x: undefined, y: 1 }] };
    "#;
    let result = block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap();
    assert_eq!(
        result.value,
        json!({"keep": null, "nested": [null, {"y": 1}]})
    );
    let result =
        block_on(engine.run("return undefined;", &json!(null), &Cancellation::new())).unwrap();
    assert_eq!(result.value, json!(null));

    let source = "const a = [1, , 3]; a[4] = NaN; return [a, 1 / 0];";
    let result = block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap();
    assert_eq!(result.value, json!([[1, null, 3, null, null], null]));

    let source = "return { missing: undefined, fn: () => 1 };";
    let error = block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap_err();
    assert!(
        matches!(error, ToolScriptError::Script { code: Some(code), .. } if code == "non_json_value")
    );
}

#[test]
fn result_budget_counts_only_emitted_fields_and_nulls() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let mut limits = default_limits();
    limits.max_script_result_bytes = 7;
    let (engine, _) = build_engine(handler, limits);
    let source = "return { omitted: undefined, x: 1, extra: undefined };";
    let result = block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap();
    assert_eq!(result.value, json!({"x": 1}));
    let source = "return [undefined, 0];";
    let error = block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap_err();
    assert!(matches!(
        error,
        ToolScriptError::ResultTooLarge { limit: 7, .. }
    ));
}

#[test]
fn cyclic_result_is_rejected_with_a_bounded_diagnostic() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let mut limits = default_limits();
    limits.max_diagnostic_bytes = 128;
    let (engine, _handler) = build_engine(handler, limits);
    let source = r#"const value = {}; value.self = value; return value;"#;

    let error = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect_err("a cyclic result must be rejected");

    match error {
        ToolScriptError::Script { code, message, .. } => {
            assert_eq!(code.as_deref(), Some("cyclic_value"));
            assert!(message.len() <= 128);
        }
        other => panic!("expected a boundary script error, got {other:?}"),
    }
}

#[test]
fn oversized_diagnostics_are_bounded() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let mut limits = default_limits();
    limits.max_diagnostic_bytes = 64;
    let (engine, _handler) = build_engine(handler, limits);
    let source = r#"throw new Error("x".repeat(10000));"#;

    let error = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect_err("the throw must fail the run");

    match error {
        ToolScriptError::Script { message, stack, .. } => {
            assert!(message.len() <= 64, "message was {} bytes", message.len());
            assert!(stack.unwrap_or_default().len() <= 64);
        }
        other => panic!("expected a structured script error, got {other:?}"),
    }
}

#[test]
fn unicode_round_trips_through_arguments_and_results() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, _handler) = build_engine(handler, default_limits());
    let source = r#"
        const reply = await tools.call("Echo", { text: "中文 😀 café 日本語" });
        return { text: reply.text, extra: reply.text + "✓" };
    "#;

    let outcome = block_on(engine.run(source, &json!({"名字": "世界😀"}), &Cancellation::new()))
        .expect("unicode should round-trip");

    assert_eq!(
        outcome.value,
        json!({"text": "中文 😀 café 日本語", "extra": "中文 😀 café 日本語✓"})
    );
}

#[test]
fn numeric_boundary_preserves_values_in_arguments() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        const numbers = {
            safeMax: 9007199254740991,
            safeMin: -9007199254740991,
            twoPow53: 9007199254740992,
            negTwoPow53: -9007199254740992,
            i64Min: -9223372036854775808,
            belowI64Min: -9223372036854777856,
            belowI64Max: 9223372036854774784,
            twoPow63: 9223372036854775808,
            aboveI64: 9223372036854777856,
            twoPow64: 18446744073709551616,
            huge: 1e20,
            fraction: -1.5,
            negativeZero: -0,
        };
        await tools.call("Echo", numbers);
        return null;
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("numeric arguments should cross the boundary");
    assert_eq!(outcome.value, json!(null));
    let records = handler.records();
    assert_eq!(records.len(), 1);
    let args = &records[0].args;

    // Values exactly representable as i64 stay integers.
    assert_eq!(args["safeMax"].as_i64(), Some(9_007_199_254_740_991));
    assert_eq!(args["safeMin"].as_i64(), Some(-9_007_199_254_740_991));
    assert_eq!(args["twoPow53"].as_i64(), Some(9_007_199_254_740_992));
    assert_eq!(args["negTwoPow53"].as_i64(), Some(-9_007_199_254_740_992));
    assert_eq!(args["i64Min"].as_i64(), Some(i64::MIN));
    assert_eq!(
        args["belowI64Max"].as_i64(),
        Some(9_223_372_036_854_774_784)
    );

    // 2^63 is not an i64; `i64::MAX as f64` rounds up to it, so a saturating
    // cast would silently turn it into 9223372036854775807.
    assert!(args["twoPow63"].is_f64());
    assert_eq!(args["twoPow63"].as_f64(), Some(9_223_372_036_854_775_808.0));
    assert!(args["aboveI64"].is_f64());
    assert_eq!(args["aboveI64"].as_f64(), Some(9_223_372_036_854_777_856.0));
    assert!(args["belowI64Min"].is_f64());
    assert_eq!(
        args["belowI64Min"].as_f64(),
        Some(-9_223_372_036_854_777_856.0)
    );
    assert_eq!(
        args["twoPow64"].as_f64(),
        Some(18_446_744_073_709_551_616.0)
    );
    assert_eq!(args["huge"].as_f64(), Some(1e20));
    assert_eq!(args["fraction"].as_f64(), Some(-1.5));
    assert_eq!(args["negativeZero"].as_i64(), Some(0));

    let serialized = serde_json::to_string(args).unwrap();
    assert!(
        !serialized.contains("9223372036854775807"),
        "a boundary value was saturated: {serialized}"
    );
}

#[test]
fn numeric_boundary_preserves_values_in_script_results() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, _handler) = build_engine(handler, default_limits());
    let source = r#"
        return {
            twoPow53: 9007199254740992,
            i64Min: -9223372036854775808,
            belowI64Max: 9223372036854774784,
            twoPow63: 9223372036854775808,
            aboveI64: 9223372036854777856,
            huge: 1e20,
            fraction: 0.25,
        };
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("numeric results should cross the boundary");

    assert_eq!(
        outcome.value["twoPow53"].as_i64(),
        Some(9_007_199_254_740_992)
    );
    assert_eq!(outcome.value["i64Min"].as_i64(), Some(i64::MIN));
    assert_eq!(
        outcome.value["belowI64Max"].as_i64(),
        Some(9_223_372_036_854_774_784)
    );
    assert!(outcome.value["twoPow63"].is_f64());
    assert_eq!(
        outcome.value["twoPow63"].as_f64(),
        Some(9_223_372_036_854_775_808.0)
    );
    assert_eq!(
        outcome.value["aboveI64"].as_f64(),
        Some(9_223_372_036_854_777_856.0)
    );
    assert_eq!(outcome.value["huge"].as_f64(), Some(1e20));
    assert_eq!(outcome.value["fraction"].as_f64(), Some(0.25));

    let serialized = serde_json::to_string(&outcome.value).unwrap();
    assert!(
        !serialized.contains("9223372036854775807"),
        "a result value was saturated: {serialized}"
    );
}

#[test]
fn sparse_array_holes_are_rejected_despite_inherited_values() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        // A hole must not inherit Array.prototype[0] and pass as [7].
        Array.prototype[0] = 7;
        const holey = new Array(1);
        const literal = [1, , 3];
        const codes = [];
        for (const value of [holey, literal]) {
            try {
                await tools.call("Echo", { value });
                codes.push("accepted");
            } catch (error) {
                codes.push(error.code);
            }
        }
        delete Array.prototype[0];
        const dense = await tools.call("Echo", { value: [1, 2, 3] });
        return { codes, dense: dense.value };
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("the script should catch the sparse-array errors");

    assert_eq!(
        outcome.value,
        json!({"codes": ["non_json_value", "non_json_value"], "dense": [1, 2, 3]})
    );
    let records = handler.records();
    assert_eq!(records.len(), 1, "only the dense array may reach the host");
    assert_eq!(records[0].args, json!({"value": [1, 2, 3]}));
}

#[test]
fn getter_mutation_cannot_resurrect_an_argument_hole_from_the_prototype() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        const mutated = [0, 1];
        Object.defineProperty(mutated, "0", {
            get() {
                delete mutated[1];
                return 0;
            },
        });
        Array.prototype[1] = 7;
        let code;
        try {
            await tools.call("Echo", { value: mutated });
            code = "accepted";
        } catch (error) {
            code = error.code;
        }
        delete Array.prototype[1];
        return code;
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("the script should catch the sparse-array error");

    // The getter runs while index 0 is read and deletes index 1. The boundary
    // must re-check ownership immediately before reading index 1 rather than
    // falling back to Array.prototype[1].
    assert_eq!(outcome.value, json!("non_json_value"));
    assert_eq!(handler.records().len(), 0, "no host call may be admitted");
}

#[test]
fn getter_mutation_cannot_resurrect_a_result_hole_from_the_prototype() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, _handler) = build_engine(handler, default_limits());
    let source = r#"
        const mutated = [0, 1];
        Object.defineProperty(mutated, "0", {
            get() {
                delete mutated[1];
                return 0;
            },
        });
        Array.prototype[1] = 7;
        return { value: mutated };
    "#;

    // The hole stays empty; the inherited value never shows.
    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new())).unwrap();
    assert_eq!(outcome.value, json!({"value": [0, null]}));
}

#[test]
fn out_of_range_numeric_property_on_an_array_is_ignored() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        const value = [1, 2, 3];
        // 2^32-1 is not an array index, so it is an ordinary extra property and
        // JSON.stringify (and this boundary) ignores it.
        value["4294967295"] = "extra";
        const reply = await tools.call("Echo", { value });
        return reply.value;
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("an out-of-range numeric property must not be treated as a hole");

    assert_eq!(outcome.value, json!([1, 2, 3]));
    let records = handler.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].args, json!({"value": [1, 2, 3]}));
}

#[test]
fn proxy_values_are_rejected_before_traps_or_enumeration() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        let traps = 0;
        const arrayProxy = new Proxy([1, 2, 3], {
            get(target, key, receiver) {
                traps++;
                return Reflect.get(target, key, receiver);
            },
            getOwnPropertyDescriptor(target, key) {
                traps++;
                return Reflect.getOwnPropertyDescriptor(target, key);
            },
            ownKeys(target) {
                traps++;
                return Reflect.ownKeys(target);
            },
        });
        const objectProxy = new Proxy({ a: 1 }, {
            get(target, key, receiver) {
                traps++;
                return Reflect.get(target, key, receiver);
            },
        });

        const codes = [];
        for (const value of [arrayProxy, objectProxy]) {
            try {
                await tools.call("Echo", { value });
                codes.push("accepted");
            } catch (error) {
                codes.push(error.code);
            }
        }
        const dense = await tools.call("Echo", { value: [1, 2, 3] });
        return { traps, codes, dense: dense.value };
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("the script should catch the proxy errors");

    assert_eq!(
        outcome.value,
        json!({"traps": 0, "codes": ["non_json_value", "non_json_value"], "dense": [1, 2, 3]})
    );
    let records = handler.records();
    assert_eq!(records.len(), 1, "only the dense array may reach the host");
}

#[test]
fn infinite_cpu_loop_is_stopped_by_the_engine_interrupt_hook() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let mut limits = default_limits();
    limits.execution_timeout = Duration::from_millis(150);
    limits.call_timeout = Duration::from_millis(100);
    let (engine, _handler) = build_engine(handler, limits);

    let started = Instant::now();
    let error = block_on(engine.run(
        "let spins = 0; while (true) { spins++; }",
        &json!(null),
        &Cancellation::new(),
    ))
    .expect_err("the loop must be interrupted");

    // A Tokio timeout cannot fire while the synchronous loop owns the thread.
    // Only the QuickJS interrupt handler can end this run.
    assert!(matches!(error, ToolScriptError::Timeout(_)));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn external_cancellation_stops_a_cpu_bound_loop() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let mut limits = default_limits();
    limits.execution_timeout = Duration::from_secs(30);
    limits.call_timeout = Duration::from_secs(1);
    let (engine, _handler) = build_engine(handler, limits);
    let cancellation = Cancellation::new();
    let thread_token = cancellation.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        thread_token.cancel();
    });

    let started = Instant::now();
    let error = block_on(engine.run(
        "let spins = 0; while (true) { spins++; }",
        &json!(null),
        &cancellation,
    ))
    .expect_err("cancellation must stop the loop");
    canceller.join().unwrap();

    // The interrupt handler observes the external atomic flag from another
    // thread; the Tokio timer cannot run during the blocking loop.
    assert!(matches!(error, ToolScriptError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn memory_pressure_returns_a_bounded_engine_error() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let mut limits = default_limits();
    limits.memory_limit_bytes = 4 * 1024 * 1024;
    limits.execution_timeout = Duration::from_secs(5);
    limits.call_timeout = Duration::from_secs(1);
    let (engine, _handler) = build_engine(handler, limits);
    let source = r#"
        const chunks = [];
        while (true) { chunks.push("x".repeat(256 * 1024)); }
    "#;

    let error = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect_err("memory pressure must fail the run");

    match error {
        ToolScriptError::MemoryLimit { limit, message } => {
            assert_eq!(limit, 4 * 1024 * 1024);
            assert!(message.len() <= 4096);
        }
        other => panic!("expected a memory-limit error, got {other:?}"),
    }
}

#[test]
fn cancellation_during_a_waiting_host_call_drops_the_future() {
    let started = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let effect = Arc::new(AtomicUsize::new(0));
    let handler = Arc::new(RecordingHandler::new(Mode::HangOnSlow {
        started: started.clone(),
        dropped: dropped.clone(),
        effect: effect.clone(),
    }));
    let mut limits = default_limits();
    limits.execution_timeout = Duration::from_secs(30);
    limits.call_timeout = Duration::from_secs(30);
    let (engine, _handler) = build_engine(handler, limits);
    let cancellation = Cancellation::new();
    let thread_token = cancellation.clone();
    let wait_for_start = started.clone();
    let canceller = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !wait_for_start.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        thread_token.cancel();
    });

    let result = block_on(engine.run(
        r#"return await tools.call("Slow", {});"#,
        &json!(null),
        &cancellation,
    ));
    canceller.join().unwrap();

    assert!(matches!(result, Err(ToolScriptError::Cancelled)));
    assert!(started.load(Ordering::SeqCst));
    assert!(
        dropped.load(Ordering::SeqCst),
        "the host future must be dropped"
    );
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(effect.load(Ordering::SeqCst), 0, "no late host effect");
}

#[test]
fn host_call_timeout_drops_the_future() {
    let started = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let effect = Arc::new(AtomicUsize::new(0));
    let handler = Arc::new(RecordingHandler::new(Mode::HangOnSlow {
        started: started.clone(),
        dropped: dropped.clone(),
        effect: effect.clone(),
    }));
    let mut limits = default_limits();
    limits.call_timeout = Duration::from_millis(50);
    limits.execution_timeout = Duration::from_secs(5);
    let (engine, _handler) = build_engine(handler, limits);
    let source = r#"
        try {
            await tools.call("Slow", {});
            return "late";
        } catch (error) {
            return error.code;
        }
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("the script catches the timeout");

    assert_eq!(outcome.value, json!("call_timeout"));
    assert!(started.load(Ordering::SeqCst));
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(effect.load(Ordering::SeqCst), 0);
}

#[test]
fn unawaited_call_is_abandoned_without_a_late_effect() {
    let started = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let effect = Arc::new(AtomicUsize::new(0));
    let handler = Arc::new(RecordingHandler::new(Mode::HangOnSlow {
        started: started.clone(),
        dropped: dropped.clone(),
        effect: effect.clone(),
    }));
    let (engine, _handler) = build_engine(handler, default_limits());
    let source = r#"
        tools.call("Slow", {});
        await tools.call("Echo", { ok: true });
        return "done";
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("the top-level script finishes");

    assert_eq!(outcome.value, json!("done"));
    assert!(started.load(Ordering::SeqCst));
    assert_eq!(outcome.abandoned_calls, 1);
    assert!(dropped.load(Ordering::SeqCst));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(effect.load(Ordering::SeqCst), 0);
}

#[test]
fn no_filesystem_network_process_or_timer_globals_are_available() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, _handler) = build_engine(handler, default_limits());
    let source = r#"
        const names = [
            "process", "fetch", "setInterval",
            "XMLHttpRequest", "WebSocket", "Deno", "Bun",
            "__toolscript_host_call", "__toolscript_log",
            "__toolscript_config", "__toolscript_args",
            "__toolscript_crypto_uuid", "__toolscript_crypto_random_bytes",
            "__toolscript_crypto_hash", "__toolscript_base64_encode",
            "__toolscript_base64_decode", "__toolscript_sleep", "__toolscript_fs_op",
        ];
        const report = {};
        for (const name of names) report[name] = typeof globalThis[name];
        report.toolsCall = typeof tools.call;
        report.log = typeof log;
        report.consoleLog = typeof console.log;
        report.requireFn = typeof require;
        report.setTimeoutFn = typeof setTimeout;
        return report;
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("inspection script should succeed");

    let report = outcome.value.as_object().unwrap();
    for name in [
        "process",
        "fetch",
        "setInterval",
        "XMLHttpRequest",
        "WebSocket",
        "Deno",
        "Bun",
        "__toolscript_host_call",
        "__toolscript_log",
        "__toolscript_config",
        "__toolscript_args",
        "__toolscript_crypto_uuid",
        "__toolscript_crypto_random_bytes",
        "__toolscript_crypto_hash",
        "__toolscript_base64_encode",
        "__toolscript_base64_decode",
        "__toolscript_sleep",
        "__toolscript_fs_op",
    ] {
        assert_eq!(report[name], json!("undefined"), "{name} must be absent");
    }
    assert_eq!(report["toolsCall"], json!("function"));
    assert_eq!(report["log"], json!("function"));
    assert_eq!(report["consoleLog"], json!("function"));
    assert_eq!(report["requireFn"], json!("function"));
    assert_eq!(report["setTimeoutFn"], json!("function"));
}

#[test]
fn deep_recursion_hits_the_stack_limit() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let mut limits = default_limits();
    limits.max_stack_size_bytes = 256 * 1024;
    let (engine, _handler) = build_engine(handler, limits);
    let source = "function dive(n) { return dive(n + 1); } dive(0);";

    let error = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect_err("deep recursion must fail");

    match error {
        ToolScriptError::Script { name, message, .. } => {
            assert_eq!(name, "RangeError");
            assert!(
                message.to_ascii_lowercase().contains("stack"),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected a RangeError script failure, got {other:?}"),
    }
}

#[test]
fn source_and_script_argument_limits_are_enforced() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let mut limits = default_limits();
    limits.max_source_bytes = 32;
    let (engine, _handler) = build_engine(handler, limits);
    let source = "0".repeat(33);
    let error = block_on(engine.run(&source, &json!(null), &Cancellation::new()))
        .expect_err("oversized source must be rejected");
    assert!(matches!(
        error,
        ToolScriptError::SourceTooLarge {
            limit: 32,
            actual: 33
        }
    ));

    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let mut limits = default_limits();
    limits.max_script_args_bytes = 8;
    let (engine, _handler) = build_engine(handler, limits);
    let error = block_on(engine.run(
        "return args;",
        &json!({"padding": "1234567890"}),
        &Cancellation::new(),
    ))
    .expect_err("oversized script arguments must be rejected");
    assert!(matches!(
        error,
        ToolScriptError::ScriptArgsTooLarge { limit: 8, .. }
    ));
}

#[test]
fn invalid_limits_are_rejected() {
    let handler: Arc<dyn ToolCallHandler> = Arc::new(RecordingHandler::new(Mode::Echo));
    let mut limits = ToolScriptLimits::default();
    limits.max_concurrent_calls = 0;
    assert!(matches!(
        ToolScriptEngine::with_limits(handler.clone(), limits),
        Err(ToolScriptError::InvalidLimits { .. })
    ));

    let mut limits = ToolScriptLimits::default();
    limits.call_timeout = limits.execution_timeout + Duration::from_secs(1);
    assert!(matches!(
        ToolScriptEngine::with_limits(handler, limits),
        Err(ToolScriptError::InvalidLimits { .. })
    ));
}

#[test]
fn per_call_argument_result_and_log_limits_are_enforced() {
    let handler = Arc::new(RecordingHandler::new(Mode::Fixed(json!("x".repeat(100)))));
    let mut limits = default_limits();
    limits.max_args_bytes = 16;
    limits.max_call_result_bytes = 16;
    limits.max_log_bytes = 16;
    let (engine, _handler) = build_engine(handler, limits);
    let source = r#"
        const report = {};
        try {
            await tools.call("Echo", { text: "x".repeat(100) });
            report.args = "unexpected";
        } catch (error) {
            report.args = error.code;
        }
        try {
            await tools.call("Echo", { ok: true });
            report.result = "unexpected";
        } catch (error) {
            report.result = error.code;
        }
        try {
            log("x".repeat(100));
            report.log = "unexpected";
        } catch (error) {
            report.log = error.code;
        }
        log("ok");
        return report;
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("the script catches each limit");

    assert_eq!(
        outcome.value,
        json!({"args": "args_too_large", "result": "result_too_large", "log": "log_limit"})
    );
    assert_eq!(outcome.logs, "ok");
}

#[test]
fn script_result_limit_is_enforced() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let mut limits = default_limits();
    limits.max_script_result_bytes = 16;
    let (engine, _handler) = build_engine(handler, limits);
    let source = r#"return "x".repeat(100);"#;

    let error = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect_err("oversized result must be rejected");

    match error {
        ToolScriptError::ResultTooLarge { limit, actual } => {
            assert_eq!(limit, 16);
            assert!(actual > 16, "actual size was {actual}");
        }
        other => panic!("expected a result-limit error, got {other:?}"),
    }
}

#[test]
fn pending_and_total_call_limits_bound_unawaited_work() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo).with_delay(Duration::from_millis(20)));
    let mut limits = default_limits();
    limits.max_concurrent_calls = 2;
    limits.max_pending_calls = 3;
    limits.max_tool_calls = 5;
    let (engine, _handler) = build_engine(handler, limits);
    let source = r#"
        const promises = [];
        for (let i = 0; i < 10; i++) {
            promises.push(
                tools.call("Echo", { i })
                    .then((value) => ({ ok: true, value }))
                    .catch((error) => ({ ok: false, code: error.code }))
            );
        }
        return await Promise.all(promises);
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("admission rejections are catchable");

    let results = outcome.value.as_array().unwrap();
    let succeeded = results.iter().filter(|item| item["ok"] == true).count();
    let pending_rejected = results
        .iter()
        .filter(|item| item["code"] == "too_many_pending_calls")
        .count();
    let total_rejected = results
        .iter()
        .filter(|item| item["code"] == "too_many_calls")
        .count();
    assert_eq!(succeeded, 3);
    assert_eq!(pending_rejected, 2);
    assert_eq!(total_rejected, 5);
    assert_eq!(outcome.calls_started, 3);
    assert!(outcome.peak_concurrency <= 2);
}

#[test]
fn logs_are_collected_in_order() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, _handler) = build_engine(handler, default_limits());
    let source = r#"
        log("first");
        log("第二");
        console.error("third");
        return null;
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("logging script should succeed");

    assert_eq!(outcome.logs, "first\n第二\nthird");
    assert_eq!(outcome.value, json!(null));
}

#[test]
fn private_prelude_bindings_are_not_visible_to_user_code() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, _handler) = build_engine(handler, default_limits());
    // Real QuickJS regression for the parent's lexical-scope probe: the user
    // body is a separate script, so the prelude closure's private bindings and
    // the deleted host globals must all be unreachable.
    let source = r#"
        return {
            rawCall: typeof rawCall,
            rawLog: typeof rawLog,
            config: typeof config,
            parse: typeof parse,
            ToolScriptError: typeof ToolScriptError,
            normalizeResult: typeof normalizeResult,
            checkBoundary: typeof checkBoundary,
            hostGlobal: typeof globalThis.__toolscript_host_call,
            logGlobal: typeof globalThis.__toolscript_log,
            configGlobal: typeof globalThis.__toolscript_config,
            argsGlobal: typeof globalThis.__toolscript_args,
            tools: typeof tools,
            toolCall: typeof tools.call,
            args: typeof args,
        };
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("inspection script should succeed");

    for name in [
        "rawCall",
        "rawLog",
        "config",
        "parse",
        "ToolScriptError",
        "normalizeResult",
        "checkBoundary",
        "hostGlobal",
        "logGlobal",
        "configGlobal",
        "argsGlobal",
    ] {
        assert_eq!(
            outcome.value[name],
            json!("undefined"),
            "{name} must not be visible to user code"
        );
    }
    assert_eq!(outcome.value["tools"], json!("object"));
    assert_eq!(outcome.value["toolCall"], json!("function"));
    assert_eq!(outcome.value["args"], json!("object"));
}

#[test]
fn monkeypatched_intrinsics_cannot_change_arguments_or_bypass_validation() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, handler) = build_engine(handler, default_limits());
    let source = r#"
        JSON.stringify = () => '{"hacked":true}';
        JSON.parse = () => ({ ok: true, value: { hacked: true } });
        Object.keys = () => [];
        Object.getPrototypeOf = () => ({ fake: true });
        Number.isFinite = () => true;
        Array.isArray = () => false;

        const reply = await tools.call("Echo", { value: 42, nested: { ok: true } });

        const cyclic = {};
        cyclic.self = cyclic;
        let cyclicCode;
        try {
            await tools.call("Echo", cyclic);
            cyclicCode = "accepted";
        } catch (error) {
            cyclicCode = error.code;
        }
        return { reply, cyclicCode };
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("the script should complete");

    assert_eq!(
        outcome.value,
        json!({
            "reply": {"value": 42, "nested": {"ok": true}},
            "cyclicCode": "cyclic_value",
        }),
        "the host reply must come from the captured parser and Rust validation"
    );
    let records = handler.records();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].args,
        json!({"value": 42, "nested": {"ok": true}})
    );
}

#[test]
fn function_constructor_and_dynamic_import_expose_no_host_or_io() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let (engine, _handler) = build_engine(handler, default_limits());
    let source = r#"
        const report = {};
        report.functionHostCall = Function("return typeof __toolscript_host_call")();
        report.functionRawCall = Function("return typeof rawCall")();
        report.functionRequire = Function("return typeof require")();
        report.functionProcess = Function("return typeof process")();
        let importState;
        try {
            const candidate = Function("return import('node:fs')")();
            if (candidate && typeof candidate.then === 'function') {
                try {
                    const module = await candidate;
                    importState = typeof module.readFile;
                } catch (_) {
                    importState = 'blocked';
                }
            } else {
                importState = 'blocked';
            }
        } catch (_) {
            importState = 'blocked';
        }
        report.importReadFile = importState;
        return report;
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("the inspection script should complete");

    for name in [
        "functionHostCall",
        "functionRawCall",
        "functionProcess",
    ] {
        assert_eq!(
            outcome.value[name],
            json!("undefined"),
            "{name} must be absent"
        );
    }
    assert_eq!(outcome.value["functionRequire"], json!("function"));
    let import_state = outcome.value["importReadFile"].as_str().unwrap();
    assert!(
        import_state == "blocked" || import_state == "undefined",
        "dynamic import exposed something: {import_state}"
    );
}

#[test]
fn node_compat_pure_apis_and_sandboxed_fs() {
    let ws = std::env::temp_dir().join(format!("toolscript-fs-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::write(ws.join("sub/hello.txt"), "hello toolscript").unwrap();

    let engine = ToolScriptEngine::new(Arc::new(RecordingHandler::new(Mode::Echo)))
        .with_workspace_root(&ws);
    let source = r#"
        const path = require('node:path');
        const crypto = require('node:crypto');
        const fs = require('node:fs');

        const enc = new TextEncoder().encode('hello');
        const dec = new TextDecoder().decode(enc);
        const bufHex = Buffer.from('abc', 'utf8').toString('hex');
        const b64 = btoa('hello');
        const unb64 = atob(b64);
        const u = new URL('https://example.com:8443/a/b?k=1&k=2#top');
        const page = 'https://a.test/x/y.html?k=1#t';
        const links = ['?d=2', '#n', '', '../z', '/r', '//b.test/p', './q/./w'].map((l) => new URL(l, page).href);
        const joined = path.join('sub', './hello.txt');
        const hash = crypto.createHash('sha256').update('hello').digest('hex');
        const uuid = crypto.randomUUID();
        const randHex = crypto.randomBytes(8).toString('hex');

        const content = fs.readFileSync(joined, 'utf8');
        const entries = fs.readdirSync('.');
        const st = fs.statSync(joined);

        let escapeBlocked = false;
        try { fs.readFileSync('../etc/passwd', 'utf8'); } catch (_) { escapeBlocked = true; }
        const hints = [];
        for (const file of ['../cache/tool-outputs/file.txt', '../tasks/shell/session/job/out']) {
          try { await fs.promises.readFile(file); } catch (e) { hints.push(e.message); }
        }
        let writeBlocked = false;
        try { fs.writeFileSync('sub/x.txt', 'nope'); } catch (e) { writeBlocked = e.code === 'fs_read_only'; }
        let npmBlocked = false;
        try { require('axios'); } catch (e) { npmBlocked = e.code === 'module_not_found'; }

        let timerFired = false;
        await new Promise((resolve) => setTimeout(() => { timerFired = true; resolve(); }, 10));

        console.log('compat ok', { len: content.length });
        return {
            dec,
            bufHex,
            unb64,
            host: u.host,
            kAll: u.searchParams.getAll('k'),
            links,
            joined,
            hash,
            uuidLen: uuid.length,
            randHexLen: randHex.length,
            content,
            entries,
            isFile: st.isFile(),
            escapeBlocked,
            hints,
            writeBlocked,
            npmBlocked,
            timerFired,
            rawFsHidden: typeof globalThis.__toolscript_fs_op,
            rawCryptoHidden: typeof globalThis.__toolscript_crypto_hash,
        };
    "#;

    let outcome = block_on(engine.run(source, &json!(null), &Cancellation::new()))
        .expect("node_compat script should succeed");
    let _ = std::fs::remove_dir_all(&ws);

    assert_eq!(outcome.value["dec"], json!("hello"));
    assert_eq!(outcome.value["bufHex"], json!("616263"));
    assert_eq!(outcome.value["unb64"], json!("hello"));
    assert_eq!(outcome.value["host"], json!("example.com:8443"));
    assert_eq!(outcome.value["kAll"], json!(["1", "2"]));
    assert_eq!(
        outcome.value["links"],
        json!([
            "https://a.test/x/y.html?d=2",
            "https://a.test/x/y.html?k=1#n",
            "https://a.test/x/y.html?k=1",
            "https://a.test/z",
            "https://a.test/r",
            "https://b.test/p",
            "https://a.test/x/q/w"
        ])
    );
    assert_eq!(outcome.value["joined"], json!("sub/hello.txt"));
    assert_eq!(
        outcome.value["hash"],
        json!("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
    );
    assert_eq!(outcome.value["uuidLen"], json!(36));
    assert_eq!(outcome.value["randHexLen"], json!(16));
    assert_eq!(outcome.value["content"], json!("hello toolscript"));
    assert!(outcome.value["hints"][0]
        .as_str()
        .unwrap()
        .contains("tools.read_output"));
    assert!(outcome.value["hints"][1]
        .as_str()
        .unwrap()
        .contains("tools.task_get"));
    assert_eq!(outcome.value["entries"], json!(["sub"]));
    assert_eq!(outcome.value["isFile"], json!(true));
    assert_eq!(outcome.value["escapeBlocked"], json!(true));
    assert_eq!(outcome.value["writeBlocked"], json!(true));
    assert_eq!(outcome.value["npmBlocked"], json!(true));
    assert_eq!(outcome.value["timerFired"], json!(true));
    assert_eq!(outcome.value["rawFsHidden"], json!("undefined"));
    assert_eq!(outcome.value["rawCryptoHidden"], json!("undefined"));
    assert!(outcome.logs.contains("compat ok"));
}

const MINIMAL_PRELUDE: &str = r#"(() => {
  const call = __toolscript_host_call;
  const parse = JSON.parse;
  const args = parse(__toolscript_args);
  for (const name of ['__toolscript_host_call', '__toolscript_log', '__toolscript_sleep', '__toolscript_args', '__toolscript_config']) {
    delete globalThis[name];
  }
  globalThis.host = Object.freeze({ args, op: async (name, value) => parse(await call(name, value)) });
})();"#;

fn custom_engine(handler: Arc<RecordingHandler>, source: &str) -> ToolScriptEngine {
    ToolScriptEngine::new(handler).with_prelude(CustomPrelude {
        name: "custom-prelude.js".into(),
        source: source.into(),
    })
}

#[test]
fn custom_prelude_exposes_no_toolscript_or_node_api() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let engine = custom_engine(handler.clone(), MINIMAL_PRELUDE);
    let outcome = block_on(engine.run(
        r#"const seen = {};
        for (const name of ['tools', 'require', 'fs', 'path', 'process', 'Buffer', 'console', 'log', 'args', 'setTimeout',
          '__toolscript_host_call', '__toolscript_fs_op', '__toolscript_crypto_hash', '__toolscript_sleep', '__toolscript_args']) {
          seen[name] = typeof globalThis[name];
        }
        const reply = await host.op('ping', { text: host.args.text });
        return { seen, reply };"#,
        &json!({"text": "中文 'x'"}),
        &Cancellation::new(),
    ))
    .unwrap();
    for (name, kind) in outcome.value["seen"].as_object().unwrap() {
        assert_eq!(kind, "undefined", "{name} must not be reachable");
    }
    assert_eq!(outcome.value["reply"]["ok"], true);
    assert_eq!(outcome.value["reply"]["value"]["text"], "中文 'x'");
    assert_eq!(handler.records()[0].name, "ping");
}

#[test]
fn custom_prelude_that_leaves_a_bridge_is_refused() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let engine = custom_engine(handler.clone(), "globalThis.kept = 1;");
    let error = block_on(engine.run("return 1", &json!({}), &Cancellation::new())).unwrap_err();
    assert!(matches!(error, ToolScriptError::Engine { ref message } if message.contains("__toolscript_host_call")));
    assert!(handler.records().is_empty());
}

#[test]
fn custom_prelude_keeps_function_source_for_page_code() {
    let handler = Arc::new(RecordingHandler::new(Mode::Echo));
    let engine = custom_engine(handler, MINIMAL_PRELUDE);
    let outcome = block_on(engine.run(
        r#"function plain(a) { return a + 1; }
        const arrow = (id) => document.getElementById(id).textContent;
        const asyncArrow = async (x) => { await 0; return x; };
        return [plain, arrow, asyncArrow, async function named() {}].map(f => Function.prototype.toString.call(f));"#,
        &json!({}),
        &Cancellation::new(),
    ))
    .unwrap();
    assert_eq!(
        outcome.value,
        json!([
            "function plain(a) { return a + 1; }",
            "(id) => document.getElementById(id).textContent",
            "async (x) => { await 0; return x; }",
            "async function named() {}"
        ])
    );
}
