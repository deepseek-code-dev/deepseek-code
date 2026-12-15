use super::ToolDefinition;
use serde_json::json;

pub(crate) fn is_vault(name: &str) -> bool {
    matches!(name, "VaultList" | "VaultRequest" | "VaultExec")
}

pub(crate) fn definitions() -> [ToolDefinition; 3] {
    let credential = json!({"type":"string", "minLength":1, "description":"Entry name from VaultList, never a secret"});
    [
        ToolDefinition {
            name: "VaultList".into(),
            summary: Some("List local credential metadata and allowed operations".into()),
            description: "List local Vault entry metadata, never secret values. Use the name as credential for VaultRequest or VaultExec.".into(),
            input_schema: json!({"type":"object", "properties":{}, "additionalProperties":false}),
        },
        ToolDefinition {
            name: "VaultRequest".into(),
            summary: Some("Send an authenticated HTTPS request to an exact Vault target".into()),
            description: "Use a named credential at its exact registered HTTPS URL. No query, fragment, user info or custom headers. Optional JSON body except on GET. Never supply secrets. Returns HTTP status only.".into(),
            input_schema: json!({"type":"object", "properties":{
                "credential":credential,
                "method":{"type":"string","enum":["GET","POST","PUT","PATCH","DELETE"]},
                "url":{"type":"string","minLength":1},
                "body":{"description":"Optional non-secret JSON value"}
            },"required":["credential","method","url"],"additionalProperties":false}),
        },
        ToolDefinition {
            name: "VaultExec".into(),
            summary: Some("List, create or trigger a Git build for Cloudflare Pages via Vault".into()),
            description: "Run a permitted Cloudflare Pages operation, not a shell command. Omit project for list. Supply a project name for create (main branch) or deploy (trigger the existing Git integration, never upload a local directory). Never supply secrets.".into(),
            input_schema: json!({"type":"object", "properties":{
                "credential":credential,
                "operation":{"type":"string","enum":["pages.list","pages.create","pages.deploy"]},
                "project":{"type":"string","minLength":1}
            },"required":["credential","operation"],"additionalProperties":false}),
        },
    ]
}
