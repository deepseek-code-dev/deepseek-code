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

/// The reference CLI's schema. Execution still accepts this runtime's legacy
/// fields (path, server, args, settings, …) from older transcripts and agents.
pub(super) fn definition() -> super::ToolDefinition {
    super::ToolDefinition { summary: Some("Ask a language server for definitions, references or diagnostics about a file".into()), name:"LSP".into(), description:"Ask a language server about `filePath`. `goToDefinition` finds a declaration, `findReferences` lists uses, `hover` returns documentation or types, `documentSymbol` lists the file's symbols, and `workspaceSymbol` searches the workspace by `query`. `goToImplementation` finds implementations, `prepareCallHierarchy` returns the call-hierarchy item at the position, and `incomingCalls`/`outgoingCalls` list its callers or callees. The server is inferred from the file extension. `dcl lsp` in Bash shows which servers are installed, and `dcl lsp install LANGUAGE --yes` installs a missing one; no restart is needed. Starting a server needs execution approval, and the default timeout is 30 seconds.".into(), input_schema:json!({"type":"object","properties":{
        "operation":{"description":"LSP operation to perform, using the names listed in the description.","type":"string","enum":["goToDefinition","findReferences","hover","documentSymbol","workspaceSymbol","goToImplementation","prepareCallHierarchy","incomingCalls","outgoingCalls"]},
        "filePath":{"description":"Path to the file to query; relative paths resolve against the working directory.","type":"string"},
        "line":{"description":"Line number, counted from 1.","type":"integer","exclusiveMinimum":0},
        "character":{"description":"Character offset on the line, counted from 1.","type":"integer","exclusiveMinimum":0},
        "query":{"description":"Text to match in `workspaceSymbol`; an empty query usually finds nothing.","type":"string"},
        "pythonEnv":{"description":"Python only: virtual environment directory with the project's packages. Found automatically; set it when a result says the choice is unclear.","type":"string"}
    },"required":["operation","filePath","line","character"],"additionalProperties":false}) }
}
