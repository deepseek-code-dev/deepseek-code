use super::*;

pub(super) fn duplicate_tool_result(event: &EngineEvent, tools: &[message_repo::ToolCallRow]) -> bool {
    let (id, name, input, output, is_error) = match event {
        EngineEvent::ToolUseDone {
            tool_use_id,
            tool_name,
            tool_input,
            output,
            is_error,
        }
        | EngineEvent::PipelineToolResult {
            tool_use_id,
            tool_name,
            tool_input,
            output,
            is_error,
            ..
        } => (tool_use_id, tool_name, tool_input, output, is_error),
        _ => return false,
    };
    tools
        .iter()
        .find(|tool| tool.id == *id)
        .is_some_and(|tool| {
            tool.name == *name
                && tool.is_error == *is_error
                && tool.output.as_deref() == Some(output.as_str())
                && tool.input.as_deref() == Some(input.to_string().as_str())
        })
}

pub(crate) fn event_json(event: &EngineEvent) -> Option<Value> {
    event_json_with(event, false)
}

/// SDK `agentProgressSummaries` adds a concise human-readable summary.
pub(crate) fn event_json_with(event: &EngineEvent, summaries: bool) -> Option<Value> {
    if matches!(event, EngineEvent::SegmentRollover { .. }) {
        return None;
    }
    Some(match event {
        EngineEvent::SegmentRollover { .. } => unreachable!(),
        EngineEvent::ContextReset {
            session_id,
            boundary_id,
            reason,
            ..
        } => {
            let kind = match reason {
                deepseek_code_core::native_engine::tool_loop::ContextResetReason::PlanApproval => {
                    "plan_approval"
                }
                deepseek_code_core::native_engine::tool_loop::ContextResetReason::AutoCompact => {
                    "auto_compact"
                }
            };
            json!({"type":"context_reset","session_id":session_id,"boundary_id":boundary_id,"reason":kind})
        }
        EngineEvent::MediaNotice(message) => json!({"type":"notice","message":message}),
        EngineEvent::CompactionNotice(message) => {
            json!({"type":"compaction_notice","message":message})
        }
        EngineEvent::CompactionCompleted(report) => json!({"type":"compaction_notice","message":crate::compaction::completion_report(report)}),
        EngineEvent::OcrProgress(ocr) => json!({
            "type":"ocr_progress",
            "phase":ocr.phase,
            "stage":ocr.stage,
            "current":ocr.current,
            "total":ocr.total,
            "page":ocr.page,
            "backend":ocr.backend,
            "message":ocr.message,
            "done":ocr.done
        }),
        EngineEvent::ResourceAlert(alert) => json!({
            "type":"resource_alert",
            "kind":alert.kind.as_str(),
            "summary":alert.summary(),
            "details":alert.details
        }),
        EngineEvent::Text(delta) => json!({"type":"text","delta":delta}),
        EngineEvent::QueuedInput(input) => {
            json!({"type":"queued_input","text":input.text,"content":input.content,"origin":input.origin})
        }
        EngineEvent::Thinking(delta) => json!({"type":"thinking","delta":delta}),
        EngineEvent::Usage(usage) => json!({"type":"usage","usage":usage}),
        EngineEvent::MessageStart { model } => json!({"type":"message_start","model":model}),
        EngineEvent::AgentProgress {
            address,
            session_id,
            agent_type,
            status,
            tool_name,
        } => {
            let mut value = json!({"type":"agent_progress","session_id":session_id,"agent_type":agent_type,"status":status,"tool_name":tool_name});
            if let Some(address) = address { value["address"] = json!(address); }
            if summaries {
                value["summary"] = json!(match tool_name {
                    Some(tool) => format!("{agent_type}: {status} ({tool})"),
                    None => format!("{agent_type}: {status}"),
                });
            }
            value
        }
        EngineEvent::CheckpointRole { operator } => {
            json!({"type":"checkpoint_role","role":if *operator { "operator" } else { "supervisor" }})
        }
        EngineEvent::Error(error) => json!({"type":"error","error":error}),
        EngineEvent::BashExecution {
            tool_use_id,
            started_at_ms,
        } => {
            json!({"type":"bash_execution","id":tool_use_id,"started_at_ms":started_at_ms})
        }
        EngineEvent::ToolUseStart {
            tool_use_id,
            tool_name,
            tool_input,
            display_title,
            ..
        } => {
            json!({"type":"tool_start","id":tool_use_id,"name":tool_name,"input":tool_input,"display_title":display_title})
        }
        EngineEvent::ToolUseDone {
            tool_use_id,
            tool_name,
            tool_input,
            output,
            is_error,
            ..
        }
        | EngineEvent::PipelineToolResult {
            tool_use_id,
            tool_name,
            tool_input,
            output,
            is_error,
            ..
        } => {
            // The completion carries the authoritative post-hook input. Without
            // it a mirrored/worker completion renders a bare tool name.
            json!({"type":"tool_result","id":tool_use_id,"name":tool_name,"input":tool_input,"output":output,"is_error":is_error})
        }
        EngineEvent::AskUser {
            request_id,
            question,
            options,
            ..
        } => {
            json!({"type":"ask_user","request_id":request_id,"question":question,"options":options})
        }
        EngineEvent::ToolPermission {
            request_id,
            tool_name,
            input,
            ..
        } => json!({"type":"permission","request_id":request_id,"name":tool_name,"input":input}),
        _ => return None,
    })
}

pub(super) fn next_mode(mode: &str, bypass_available: bool) -> &'static str {
    match mode {
        "ask" => "accept-edits",
        "accept-edits" => "plan",
        "plan" if bypass_available => "bypass",
        "plan" | "bypass" => "auto",
        _ => "ask",
    }
}
