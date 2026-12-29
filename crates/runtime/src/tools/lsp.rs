//! Runtime policy and public tool contract. The engine owns stdio and process state.
use anyhow::{Context, Result};
use deepseek_code_tool_lsp as engine;
use serde_json::{json, Value};

pub(crate) use engine::validate_configuration;
pub use engine::{configure, shutdown_all, status};

pub(crate) fn project_summary(cwd: &str) -> Option<String> {
    engine::servers::INSTALL_DIR.sync_scope(super::lsp_servers::install_dir().ok(), || {
        engine::project_summary(cwd)
    })
}

pub(crate) async fn passive_feedback(cwd: &str, file: &str) -> Option<Value> {
    let file = super::resolve_path(file, cwd).ok()?;
    engine::passive_feedback(cwd, &file).await
}

pub(super) async fn execute(mut input: Value, cwd: &str) -> Result<Value> {
    let file = input
        .get("path")
        .unwrap_or(&input["filePath"])
        .as_str()
        .context("path is required")?;
    input["path"] = json!(super::resolve_path(file, cwd)?);
    if let Some(path) = input["pythonEnv"].as_str() {
        input["pythonEnv"] = json!(super::resolve_path(path, cwd)?);
    }
    engine::servers::INSTALL_DIR
        .scope(
            super::lsp_servers::install_dir().ok(),
            engine::execute(input, cwd),
        )
        .await
}

const OPERATIONS: &[&str] = &[
    "goToDefinition",
    "findReferences",
    "hover",
    "documentSymbol",
    "workspaceSymbol",
    "goToImplementation",
    "prepareCallHierarchy",
    "incomingCalls",
    "outgoingCalls",
    "diagnostics",
];
const POSITION_OPTIONAL: &[&str] = &["documentSymbol", "workspaceSymbol", "diagnostics"];

/// Nested calls must not pass private server launch or legacy replay fields.
pub(crate) fn validate_public_input(input: &Value) -> Result<()> {
    use anyhow::ensure;
    let object = input.as_object().context("Expected LSP argument object")?;
    for key in object.keys() {
        ensure!(
            matches!(
                key.as_str(),
                "operation"
                    | "filePath"
                    | "line"
                    | "character"
                    | "query"
                    | "pythonEnv"
                    | "raw"
                    | "timeout_secs"
            ),
            "Unknown LSP argument: {key}"
        );
    }
    let op = input["operation"]
        .as_str()
        .context("LSP operation is required")?;
    ensure!(OPERATIONS.contains(&op), "Unknown LSP operation");
    for key in ["filePath", "pythonEnv"] {
        if key == "filePath" || object.contains_key(key) {
            ensure!(
                input[key].as_str().is_some_and(
                    |path| !path.trim().is_empty() && !path.contains(['\0', '\r', '\n'])
                ),
                "Invalid LSP {key}"
            );
        }
    }
    ensure!(
        input.get("query").is_none_or(Value::is_string),
        "query must be a string"
    );
    ensure!(
        input.get("raw").is_none_or(Value::is_boolean),
        "raw must be boolean"
    );
    if let Some(timeout) = input.get("timeout_secs") {
        ensure!(
            timeout.as_u64().is_some_and(|n| (1..=120).contains(&n)),
            "LSP timeout_secs must be an integer from 1 to 120"
        );
    }
    for key in ["line", "character"] {
        if !POSITION_OPTIONAL.contains(&op) || object.contains_key(key) {
            ensure!(
                input[key]
                    .as_u64()
                    .is_some_and(|v| (1..=u32::MAX as u64).contains(&v)),
                "{key} must be a positive integer"
            );
        }
    }
    Ok(())
}

/// Legacy fields remain available for replay, not in the public schema.
pub(super) fn definition() -> super::ToolDefinition {
    super::ToolDefinition {
        summary: Some("Ask a language server for definitions, references or diagnostics about a file".into()),
        name:"LSP".into(),
        description:"Query a file's language server for definitions, references, implementations, hover, symbols, diagnostics or call hierarchy. Supply 1-based line and UTF-16 character except for documentSymbol, workspaceSymbol (use query) and diagnostics. Locations are 1-based unless raw:true. Waits for indexing within the timeout. When complete:false it is still in progress; retry before treating empty results as definitive. The file extension selects the server. Run dcl lsp to check availability and dcl lsp install LANGUAGE --yes to install. Starting a server needs execution approval.".into(),
        input_schema:json!({"type":"object","properties":{
            "operation":{"type":"string","enum":OPERATIONS},
            "filePath":{"description":"Path relative to the working directory or absolute.","type":"string","minLength":1},
            "line":{"type":"integer","minimum":1,"maximum":u32::MAX},
            "character":{"type":"integer","minimum":1,"maximum":u32::MAX},
            "query":{"description":"Text to match in workspaceSymbol.","type":"string"},
            "raw":{"description":"Return the original protocol result with 0-based positions.","type":"boolean"},
            "timeout_secs":{"description":"Total deadline including indexing and retries. Defaults to 30s, or 90s for rust-analyzer findReferences, goToImplementation, incomingCalls and workspaceSymbol.","type":"integer","minimum":1,"maximum":120},
            "pythonEnv":{"description":"Python virtual environment when automatic selection is ambiguous.","type":"string","minLength":1}
        },"required":["operation","filePath"],"if":{"properties":{"operation":{"enum":POSITION_OPTIONAL}}},"else":{"required":["line","character"]},"additionalProperties":false})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timeout_bounds_match_public_schema() {
        let schema = definition().input_schema;
        for value in [
            json!(1),
            json!(120),
            json!(0),
            json!(121),
            json!(1.5),
            json!("1"),
            Value::Null,
        ] {
            let valid = value == 1 || value == 120;
            let input =
                json!({"operation":"documentSymbol", "filePath":"a.rs", "timeout_secs":value});
            assert_eq!(validate_public_input(&input).is_ok(), valid, "{input}");
            assert_eq!(jsonschema::is_valid(&schema, &input), valid, "{input}");
        }
    }

    #[test]
    fn public_lsp_inputs_exclude_process_options_and_validate_positions() {
        let schema = definition().input_schema;
        for op in OPERATIONS {
            let mut input = json!({"operation":op,"filePath":"a.rs","raw":true});
            let optional = POSITION_OPTIONAL.contains(op);
            assert_eq!(validate_public_input(&input).is_ok(), optional);
            assert_eq!(jsonschema::is_valid(&schema, &input), optional);
            input["line"] = json!(1);
            input["character"] = json!(1);
            validate_public_input(&input).unwrap();
            for (key, value) in [
                ("line", json!(0)),
                ("character", json!(-1)),
                ("raw", json!(1)),
                ("server", json!("node")),
                ("args", json!([])),
                ("env", json!({})),
                ("path", json!("private")),
            ] {
                let mut invalid = input.clone();
                invalid[key] = value;
                assert!(validate_public_input(&invalid).is_err(), "{invalid}");
            }
        }
    }
}
