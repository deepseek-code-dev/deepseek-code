//! Translate shell arguments on the host. Never pass arbitrary JSON through to
//! the LSP executor: it also understands private server launch options.
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::path::Path;

pub(crate) const LSP_USAGE: &str = r#"Usage: dc-lsp OP FILE LINE CHARACTER
       OP: definition, references, hover, implementation, prepare, incoming, outgoing
       dc-lsp symbols FILE | dc-lsp diagnostics FILE
       dc-lsp search FILE QUERY | dc-lsp search QUERY --file FILE
       dc-lsp --json '{"operation":"goToDefinition","filePath":"src/main.rs","line":1,"character":1}'
Native operation names are also accepted. Optional JSON fields: query (search), pythonEnv, raw, timeout_secs (1–120).
Positions start at 1. Paths follow the shell cwd. FILE selects the language server.
Prints JSON on stdout. Requires a foreground session with LSP access."#;

pub(super) fn parse(args: &[String], cwd: &Path) -> Result<Value> {
    let mut input: Value = match args {
        [flag, data] if flag == "--json" => serde_json::from_str(data)?,
        [op, file] => json!({"operation":op,"filePath":file}),
        [op, file, query] => json!({"operation":op,"filePath":file,"query":query}),
        [op, query, flag, file] if flag == "--file" => {
            json!({"operation":op,"filePath":file,"query":query})
        }
        [op, file, line, character] => json!({
            "operation":op,"filePath":file,
            "line":line.parse::<u32>().context("invalid line")?,
            "character":character.parse::<u32>().context("invalid character")?,
        }),
        _ => bail!(LSP_USAGE),
    };
    let operation = match input["operation"].as_str().unwrap_or_default() {
        "definition" | "goToDefinition" => "goToDefinition",
        "references" | "findReferences" => "findReferences",
        "hover" => "hover",
        "symbols" | "documentSymbol" => "documentSymbol",
        "search" | "workspaceSymbol" => "workspaceSymbol",
        "implementation" | "goToImplementation" => "goToImplementation",
        "prepare" | "prepareCallHierarchy" => "prepareCallHierarchy",
        "incoming" | "incomingCalls" => "incomingCalls",
        "outgoing" | "outgoingCalls" => "outgoingCalls",
        "diagnostics" => "diagnostics",
        _ => bail!("unknown LSP operation\n{LSP_USAGE}"),
    };
    input["operation"] = json!(operation);
    crate::tools::validate_lsp_input(&input)?;
    if operation == "workspaceSymbol" {
        ensure!(input["query"].is_string(), "search requires a query");
    } else {
        ensure!(
            input.get("query").is_none(),
            "query is only valid for search"
        );
    }
    for key in ["filePath", "pythonEnv"] {
        if key == "pythonEnv" && input.get(key).is_none() {
            continue;
        }
        let path = input[key]
            .as_str()
            .with_context(|| format!("invalid {key}"))?;
        let absolute = cwd.join(path);
        ensure!(absolute.is_absolute(), "invalid {key}");
        input[key] = json!(absolute);
    }
    for key in ["line", "character"] {
        if input.get(key).is_none() {
            input[key] = json!(1);
        }
    }
    Ok(input)
}

#[cfg(test)]
mod tests;
