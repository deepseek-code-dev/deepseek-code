//! Model-visible ToolScript: one bounded JavaScript source that orchestrates
//! real tool calls through the executor's normal preparation and completion
//! path. Execution is owned by a durable job worker; this module only owns the
//! catalogue entry and the name checks.

pub const NAME: &str = "ToolScript";

pub fn is_toolscript(name: &str) -> bool {
    name == NAME
}

pub(super) fn definition() -> super::ToolDefinition {
    super::ToolDefinition {
        summary: Some("Run a bounded JavaScript / lightweight Node-style program (with optional tool calls)".into()),
        name: NAME.into(),
        description: "Run a bounded in-process JavaScript program (ES2020+, top-level `await`, `return`, `args`) \
that can perform pure JS / data-processing tasks or orchestrate real tools with `await tools.call(name, args)`.\n\n\
- Works on all platforms (desktop, Android, iOS) without an external Node.js binary.\n\
- Built-in globals & `require(...)` modules: `console` (captured into `logs`), `Buffer`, `TextEncoder`/`TextDecoder`, \
`atob`/`btoa`, `URL`/`URLSearchParams`, `setTimeout`/`clearTimeout`, `path` (`node:path`), `crypto` (`node:crypto`: \
`randomUUID`, `randomBytes`, `createHash` for sha256/sha512/md5), and read-only workspace-sandboxed `fs` / `fs/promises` \
(`existsSync`, `readFileSync`, `readdirSync`, `statSync`).\n\
- No `npm` or external `node_modules`. For interactive input use top-level Bash with interaction and TaskInput outside the script.\n\
- Await shortcuts with the tool's native argument object.\n\
- Discover shortcuts with `await tools.list()` (name, shortcut, loaded, nested); `await tools.has('SQLite')` tests nested availability, not approval. `return await tools.schema('SQLite')` gives native input JSON Schema or null. Discovery, LSP, MCP, Agent and messaging need the owning session. On-demand shortcuts need no ToolLoad, including via tools.call; they do not load tools for later model requests.\n\
- Shortcuts parse JSON results automatically and otherwise return text. `tools.call(name, args)` keeps the raw result string. Both throw on failure. \
`fs.readFileSync` is workspace-only, even with full access. For other paths use Read if permitted (numbered `content`). For shell task logs use TaskGet.\n\
- `[REDACTED]` means data was changed; never treat it as raw bytes or decode it as base64. Nested history may mask more than the script result.\n\
- Return only the data you need, not whole tool envelopes. Strings and console logs are shown as text; objects remain JSON.\n\
- Each call runs with the same permissions, hooks, and history records as a direct tool call, and supports \
sequential, conditional, or `Promise.all` fan-out (mutations still run one at a time). \
One call's arguments are limited to 256 KiB. The script itself is limited to 64 KiB: load a larger workspace file with `fs.readFileSync`.\n\
- On desktop, set `run_in_background: true` to return a durable task id immediately; its end notifies you, so do not poll (TaskGet reads output, TaskStop stops it). \
The script cannot call ToolScript, ToolLoad, Workflow, interactive lifecycle tools, or a managed background Bash, Python, Node or SSH."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "source": {
                    "type": "string",
                    "description": "JavaScript source. Top-level await and `return` are supported; `args` is the JSON value passed alongside."
                },
                "description": {
                    "type": "string",
                    "description": super::SCRIPT_LABEL_DESCRIPTION
                },
                "args": {
                    "type": "object",
                    "description": "JSON value exposed to the script as `args`."
                },
                "run_in_background": {
                    "type": "boolean",
                    "default": false,
                    "description": "Return a durable task id after admission instead of waiting for the script."
                }
            },
            "required": ["source"],
            "additionalProperties": false
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_description_does_not_promise_session_shortcuts() {
        let description = definition().description;
        for method in ["call", "list", "has", "schema"] {
            assert!(description.contains(&format!("tools.{method}")));
        }
        assert!(!description.contains("tools.write"));
        assert!(description.contains("workspace-only"));
        assert!(!description.contains("tools.read_output"));
    }

    #[test]
    fn the_definition_is_discoverable_and_requires_a_source() {
        let definition = definition();
        assert_eq!(definition.name, NAME);
        assert_eq!(
            definition.input_schema["required"],
            serde_json::json!(["source"])
        );
        assert_eq!(
            definition.input_schema["properties"]["run_in_background"]["default"],
            serde_json::json!(false)
        );
        assert!(is_toolscript("ToolScript"));
        assert!(!is_toolscript("toolscript"));
    }
}
