#[test]
fn automatic_cancellation_is_distinct_from_provider_and_hook_failures() {
    for message in [
        "Autocompact interrupted; original transcript retained",
        "Autocompact task cancelled; original transcript retained",
        "Interrupted",
        "Interrupted: automatic compaction cancelled before it was saved",
        "Interrupted: automatic compaction cancelled after commit",
        "Interrupted by SDK host (session fixture)",
    ] {
        assert!(
            super::is_turn_cancel_error(&anyhow::anyhow!(message)),
            "{message}"
        );
    }
    for message in [
        "Provider request failed",
        "Hook failed",
        "Hook failed: cancel requested",
        "Autocompact task cancelled unexpectedly by provider",
        "SDK turn interrupted unexpectedly by provider",
    ] {
        assert!(
            !super::is_turn_cancel_error(&anyhow::anyhow!(message)),
            "{message}"
        );
    }
}

#[test]
fn context_reset_and_compaction_notice_serialize_distinct_reasons() {
    use deepseek_code_core::native_engine::tool_loop::{ContextResetReason, EngineEvent};
    let plan = super::event_json(&EngineEvent::ContextReset {
        session_id: "s1".into(),
        boundary_id: "b1".into(),
        assistant_id: Some("a2".into()),
        reason: ContextResetReason::PlanApproval,
    })
    .unwrap();
    assert_eq!(plan["type"], "context_reset");
    assert_eq!(plan["reason"], "plan_approval");

    let auto = super::event_json(&EngineEvent::ContextReset {
        session_id: "s1".into(),
        boundary_id: "b2".into(),
        assistant_id: Some("a3".into()),
        reason: ContextResetReason::AutoCompact,
    })
    .unwrap();
    assert_eq!(auto["type"], "context_reset");
    assert_eq!(auto["reason"], "auto_compact");

    let notice = super::event_json(&EngineEvent::CompactionNotice(
        "Auto-compacting conversation…".into(),
    ))
    .unwrap();
    assert_eq!(notice["type"], "compaction_notice");
    assert_eq!(notice["message"], "Auto-compacting conversation…");
}

#[test]
fn ocr_progress_serializes_every_field() {
    use deepseek_code_core::native_engine::tool_loop::{EngineEvent, OcrProgressEvent};
    let progress = OcrProgressEvent {
        phase: "ocr_tool".into(),
        stage: "recognizing".into(),
        current: 2,
        total: 5,
        page: Some(1),
        backend: Some("cpu".into()),
        message: "Local OCR: recognizing text 2/5".into(),
        done: false,
    };
    let value = super::event_json(&EngineEvent::OcrProgress(progress)).unwrap();
    assert_eq!(value["type"], "ocr_progress");
    assert_eq!(value["phase"], "ocr_tool");
    assert_eq!(value["stage"], "recognizing");
    assert_eq!(value["current"], 2);
    assert_eq!(value["total"], 5);
    assert_eq!(value["page"], 1);
    assert_eq!(value["backend"], "cpu");
    assert_eq!(value["message"], "Local OCR: recognizing text 2/5");
    assert_eq!(value["done"], false);

    let done = OcrProgressEvent::finished("auto_image", "Local OCR finished");
    let value = super::event_json(&EngineEvent::OcrProgress(done)).unwrap();
    assert_eq!(value["type"], "ocr_progress");
    assert_eq!(value["phase"], "auto_image");
    assert_eq!(value["stage"], "done");
    assert_eq!(value["done"], true);
    assert_eq!(value["page"], serde_json::Value::Null);
    assert_eq!(value["backend"], serde_json::Value::Null);
}

#[test]
fn resource_alerts_serialize_kind_summary_and_details() {
    use deepseek_code_core::native_engine::tool_loop::EngineEvent;
    use deepseek_code_core::services::resource_monitor::{
        ResourceAlert, ResourceKey, ResourceKind,
    };
    for (key, kind, name) in [
        (ResourceKey::Cpu, ResourceKind::Cpu, "cpu"),
        (ResourceKey::Memory, ResourceKind::Memory, "memory"),
        (
            ResourceKey::Disk("workspace, data".into()),
            ResourceKind::Disk,
            "disk",
        ),
    ] {
        let alert = ResourceAlert {
            key,
            kind,
            summary: "Low memory: 1.0 GiB available".into(),
            details: "Reduce parallel jobs.".into(),
        };
        let value = super::event_json(&EngineEvent::ResourceAlert(alert)).unwrap();
        assert_eq!(value["type"], "resource_alert");
        assert_eq!(value["kind"], name);
        assert_eq!(value["summary"], "Low memory: 1.0 GiB available");
        assert_eq!(value["details"], "Reduce parallel jobs.");
    }
}
