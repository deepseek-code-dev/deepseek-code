//! The Supervisor's two tools.
use super::task::{CHECK_TOOL, START_TOOL};
use crate::tools::ToolDefinition;
use serde_json::{json, Value};

fn tool(name: &str, description: &str, input_schema: Value) -> ToolDefinition {
    ToolDefinition {
        summary: None,
        name: name.into(),
        description: description.into(),
        input_schema,
    }
}

pub fn definitions() -> Vec<ToolDefinition> {
    let texts = |description: &str, max: u32| json!({"type":"array","maxItems":max,"items":{"type":"string"},"description":description});
    vec![
        tool(
            START_TOOL,
            "Give a task to the Operator and wait until its first check. The Operator keeps one session for the whole conversation, so a follow-up task still has its context. Returns its report, the changed files and the commands it ran. Answer with OperatorCheck.",
            json!({
                "type":"object",
                "properties":{
                    "goal":{"type":"string","description":"What the user wants, with the user's own limits. For a simple task, the request itself, lightly cleaned up."},
                    "criteria":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"string"},"description":"What must be true for the task to be accepted, and how to see it. They get the IDs C1, C2, …"},
                    "instructions":{"type":"string","description":"What to do first. Leave the implementation details to the Operator."},
                    "constraints":texts("What must not change or be done.", 20),
                    "stage":{"type":"string","description":"The current stage of a larger task."},
                    "fresh_operator":{"type":"boolean","description":"Start a new Operator session instead of going on in the earlier one. Use it for unrelated work."}
                },
                "required":["goal","criteria","instructions"],
                "additionalProperties":false
            }),
        ),
        tool(
            CHECK_TOOL,
            "Answer an Operator checkpoint. `continue` and `correct` send the Operator on and wait for the next check. `pass` runs `checks` on the host and accepts the task only if all of them exit with 0. `blocked` stops and leaves the task open.",
            json!({
                "type":"object",
                "properties":{
                    "verdict":{"type":"string","enum":["continue","correct","blocked","pass"]},
                    "progress":{"type":"boolean","description":"Whether the last segment brought the task closer. Two checks in a row without progress pause it."},
                    "reason":{"type":"string","description":"Why, from the evidence."},
                    "stop":{"type":"string","description":"For correct: what the Operator must stop doing."},
                    "next":{"type":"string","description":"For correct: what to do next (required). For continue: only if the next step changed."},
                    "verify":{"type":"string","description":"For correct: how the Operator shows that the correction worked (required)."},
                    "stage":{"type":"string","description":"The new stage, when it changed."},
                    "criteria":{"type":"array","maxItems":20,"description":"Criteria whose state you checked. For pass, every criterion that is not marked met yet.","items":{"type":"object","properties":{"id":{"type":"string"},"met":{"type":"boolean"},"evidence":{"type":"string","description":"Required when met: the command result, file or line that shows it."}},"required":["id","met"],"additionalProperties":false}},
                    "checks":texts("For pass: shell commands the host runs in the workspace, for example the tests. Each must exit with 0.", 10),
                    "out_of_scope":texts("Problems found outside the task. They are recorded for the user, not fixed.", 20)
                },
                "required":["verdict","progress","reason"],
                "additionalProperties":false
            }),
        ),
    ]
}
