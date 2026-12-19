use super::*;

fn start(criteria: &[&str]) -> StartInput {
    StartInput {
        goal: "Fix the login timeout".into(),
        instructions: "Reproduce it first".into(),
        criteria: criteria.iter().map(|text| (*text).into()).collect(),
        constraints: vec!["Keep the public API".into()],
        stage: "reproduce".into(),
    }
}

fn task(budget: Option<u32>) -> Task {
    let mut task = Task::new(&start(&["Tests pass", "No API change"]), budget, "t1").unwrap();
    task.record_segment("10 model calls", 10, Evidence::default());
    task
}

fn verdict(verdict: Verdict, progress: bool) -> CheckInput {
    CheckInput {
        verdict,
        progress,
        reason: "evidence".into(),
        stop: String::new(),
        next: String::new(),
        verify: String::new(),
        stage: String::new(),
        criteria: vec![],
        checks: vec![],
        out_of_scope: vec![],
    }
}

fn met(id: &str, evidence: &str) -> CriterionResult {
    CriterionResult {
        id: id.into(),
        met: true,
        evidence: evidence.into(),
    }
}

#[test]
fn the_operator_gets_the_whole_task_once_and_then_only_the_next_step() {
    let mut task = task(None);
    let first = task.assignment();
    for part in ["You are the Operator now", "Fix the login timeout", "Keep the public API", "C1: Tests pass", "C2: No API change", "Reproduce it first"] {
        assert!(first.contains(part), "{part}: {first}");
    }
    let mut input = verdict(Verdict::Correct, true);
    assert!(task.clone().check(&input, "t1", false).is_err(), "next and verify are required");
    input.stop = "rewriting the client".into();
    input.next = "fix the server timeout".into();
    input.verify = "cargo test login".into();
    let Outcome::Run(message) = task.check(&input, "t1", false).unwrap() else {
        panic!("the Operator goes on");
    };
    for part in [
        "You are the Operator now",
        "Stop: rewriting the client",
        "Do next: fix the server timeout",
        "Verify: cargo test login",
    ] {
        assert!(message.contains(part), "{part}: {message}");
    }
    assert!(!message.contains("C1: Tests pass"), "{message}");
    // On track: the plan is not rewritten.
    task.record_segment("10 model calls", 10, Evidence::default());
    let Outcome::Run(message) = task.check(&verdict(Verdict::Continue, true), "t1", false).unwrap() else {
        panic!("the Operator goes on");
    };
    assert!(message.contains("Carry on with the current step"), "{message}");
    assert_eq!(task.stage, "reproduce");
    assert_eq!(task.calls_used, 20);
}

#[test]
fn passing_needs_evidence_for_every_criterion() {
    let mut task = task(None);
    let mut input = verdict(Verdict::Pass, true);
    input.criteria = vec![met("C1", "12 passed")];
    let error = task.clone().check(&input, "t1", false).unwrap_err().to_string();
    assert!(error.contains("C2"), "{error}");
    input.criteria.push(met("C2", "  "));
    assert!(task.clone().check(&input, "t1", false).is_err());
    input.criteria[1] = met("C9", "diff");
    assert!(task.clone().check(&input, "t1", false).is_err());
    input.criteria[1] = met("C2", "no diff in api.rs");
    input.checks = vec!["cargo test".into()];
    assert_eq!(
        task.check(&input, "t1", false).unwrap(),
        Outcome::Verify(vec!["cargo test".into()])
    );
    assert!(task.active(), "the host's checks decide");
    task.reject();
    assert_eq!(task.status, TaskStatus::AwaitingCheck);
    task.accept();
    assert!(!task.active() && task.reminder().is_none());
    assert!(task.check(&input, "t1", false).is_err());
}

#[test]
fn two_checks_without_progress_pause_until_the_user_acts() {
    let mut task = task(None);
    let stuck = verdict(Verdict::Continue, false);
    assert!(matches!(task.check(&stuck, "t1", false).unwrap(), Outcome::Run(_)));
    task.record_segment("10 model calls", 10, Evidence::default());
    let Outcome::Stopped(text) = task.check(&stuck, "t1", false).unwrap() else {
        panic!("paused");
    };
    assert!(text.contains("2 checks in a row"), "{text}");
    assert_eq!(task.status, TaskStatus::Paused);

    // The same turn can neither resume it nor start over.
    let go = verdict(Verdict::Continue, true);
    assert!(task.clone().check(&go, "t1", false).is_err());
    assert!(task.ensure_replaceable("t1", false).is_err());
    assert!(task.ensure_replaceable("t2", false).is_ok());
    // An answer from the user or a new turn can.
    assert!(matches!(task.clone().check(&go, "t1", true).unwrap(), Outcome::Run(_)));
    assert!(matches!(task.check(&go, "t2", false).unwrap(), Outcome::Run(_)));
    assert_eq!(task.stalled, 0);
}

#[test]
fn progress_resets_the_stall_count() {
    let mut task = task(None);
    for progress in [false, true, false, true] {
        let outcome = task.check(&verdict(Verdict::Continue, progress), "t1", false).unwrap();
        assert!(matches!(outcome, Outcome::Run(_)));
        task.record_segment("10 model calls", 10, Evidence::default());
    }
}

#[test]
fn the_budget_bounds_segments_and_pauses_the_task() {
    let mut unlimited = task(None);
    unlimited.record_segment("many", 1_000_000, Evidence::default());
    assert_eq!(unlimited.segment_calls(Some(10)), Some(10));
    assert_eq!(unlimited.segment_calls(None), None);
    assert!(matches!(
        unlimited.check(&verdict(Verdict::Continue, true), "t1", false).unwrap(),
        Outcome::Run(_)
    ));
    let mut task = task(Some(15));
    assert_eq!(task.segment_calls(Some(10)), Some(5));
    assert_eq!(task.segment_calls(None), Some(5));
    assert!(matches!(
        task.check(&verdict(Verdict::Continue, true), "t1", false).unwrap(),
        Outcome::Run(_)
    ));
    task.record_segment("5 model calls", 5, Evidence::default());
    let Outcome::Stopped(text) = task.check(&verdict(Verdict::Continue, true), "t1", false).unwrap() else {
        panic!("paused");
    };
    assert!(text.contains("budget of 15"), "{text}");
    // The user lets it go on with as much again.
    assert!(matches!(
        task.check(&verdict(Verdict::Continue, true), "t2", false).unwrap(),
        Outcome::Run(_)
    ));
    assert_eq!(task.budget, Some(30));
}

#[test]
fn a_saved_task_round_trips_and_reminds_the_supervisor() {
    let mut task = task(None);
    let evidence = Evidence {
        changes: format!("src/login.rs | 12 ++\n{}", "x".repeat(1000)),
        fingerprint: Some("f".into()),
        unchanged: false,
    };
    task.record_segment("milestone", 3, evidence);
    let saved: Task = serde_json::from_str(&serde_json::to_string(&task).unwrap()).unwrap();
    assert_eq!(saved, task);
    let reminder = saved.reminder().unwrap();
    for part in ["waiting for your check", "Fix the login timeout", "C1", "src/login.rs", "Reproduce it first"] {
        assert!(reminder.contains(part), "{part}: {reminder}");
    }
    let handover = saved.handover();
    assert!(handover.contains("You are the Supervisor again") && handover.contains("src/login.rs"));
    // Older checks keep only the start of the list.
    task.record_segment("next", 3, Evidence::default());
    assert!(task.checks[1].evidence.changes.len() < 600);
    for _ in 0..40 {
        task.record_segment("next", 1, Evidence::default());
    }
    assert_eq!(task.checks.len(), KEPT_CHECKS);
    assert_eq!(task.checks.last().unwrap().number, 43);
}

#[test]
fn the_operator_status_line_is_read_from_its_last_report() {
    assert_eq!(reported_status("STATUS: done\nChanged a.rs"), Some("done"));
    assert_eq!(reported_status("text\n**STATUS: Blocked**\nwhy"), Some("blocked"));
    assert_eq!(reported_status("STATUS: milestone\n…\nSTATUS: done"), Some("done"));
    assert_eq!(reported_status("All finished"), None);
}

#[test]
fn both_roles_share_the_sessions_prompt_and_tools() {
    let base = crate::prompt::compose_system_prompt(Some("Answer in French"), Default::default());
    let prompt = system_prompt(&base);
    assert!(prompt.starts_with(base.trim_end()), "the cached prefix stays");
    for part in ["# Checkpoint", "## As the Supervisor", "## As the Operator"] {
        assert!(prompt.contains(part), "{part}");
    }
    assert!(system_prompt("").starts_with("# Checkpoint"));
    assert_eq!(without_roles(&prompt).trim_end(), base.trim_end());
    assert_eq!(session_tools(None), None);
    assert_eq!(
        session_tools(Some(vec!["Read".into()])).unwrap(),
        ["Read", START_TOOL, CHECK_TOOL]
    );
}
