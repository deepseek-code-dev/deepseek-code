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
- Await shortcuts with the tool's native argument object, e.g. `await tools.lsp({operation:'hover', filePath:'a.ts', line:1, character:1})`. \
Shorthands: `tools.bash(command)`, `tools.bash([{command:'pwd'},{command:'ls',cwd:'src'}])` (independent commands; check each results[i].ok), `tools.read(path, {limit:20})`, `tools.glob(pattern)`, `tools.grep(pattern, {path})`, \
`tools.write(path, content)`, `tools.edit(path, oldText, newText)`, `tools.apply_patch(patch)` (alias `tools.apply_path`). \
Use `tools.mcp('server','tool',args)` or `tools.mcp('mcp__server__tool',args)`, `tools.agent({description,prompt})` (foreground only, no forks).\n\
- Discover shortcuts with `await tools.list()` (name, shortcut, loaded, nested); `await tools.has('SQLite')` tests nested availability, not approval. `return await tools.schema('SQLite')` gives native input JSON Schema or null. Discovery, LSP, MCP, Agent and messaging need the owning session. On-demand shortcuts need no ToolLoad, including via tools.call; they do not load tools for later model requests.\n\
- Example: `const [g,r] = await Promise.all([tools.bash('git status --short'),tools.read('README.md',{limit:5})]); return {status:g.stdout,preview:r.content}`. Other shortcuts include `tools.context_search`, `tools.sqlite`, `tools.task_create`, `tools.task_update`, `tools.notebook_edit`, `tools.ocr_image`, `tools.node`, `tools.python`.\n\
- Shortcuts parse JSON results automatically and otherwise return text. `tools.call(name, args)` keeps the raw result string. Both throw on failure. \
`Read` adds line numbers to its `content`; use `fs.readFileSync` for plain file text.\n\
- Return only the data you need, not whole tool envelopes. Strings and console logs are shown as text; objects remain JSON.\n\
- Each call runs with the same permissions, hooks, and history records as a direct tool call, and supports \
sequential, conditional, or `Promise.all` fan-out (mutations still run one at a time). \
One call's arguments are limited to 256 KiB. The script itself is limited to 64 KiB: load a larger patch or file with `fs.readFileSync`.\n\
- On desktop, set `run_in_background: true` to return a durable task id immediately (use TaskGet / TaskStop). \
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
    fn shortcuts_are_advertised_alongside_raw_calls() {
        let description = definition().description;
        for method in ["call", "apply_patch", "apply_path", "mcp", "agent"] {
            assert!(description.contains(&format!("tools.{method}")));
        }
        assert!(!description.contains("cannot call ToolScript, Agent"));
    }

    #[test]
    fn the_definition_is_discoverable_and_requires_a_source() {
        let definition = definition();
        assert_eq!(definition.name, NAME);
        assert_eq!(definition.input_schema["required"], serde_json::json!(["source"]));
        assert_eq!(
            definition.input_schema["properties"]["run_in_background"]["default"],
            serde_json::json!(false)
        );
        assert!(is_toolscript("ToolScript"));
        assert!(!is_toolscript("toolscript"));
    }
}
