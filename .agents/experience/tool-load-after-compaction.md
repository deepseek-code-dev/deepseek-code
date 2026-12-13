---
name: tool-load-after-compaction
description: Restore successfully loaded tools across compaction without treating summary text as proof of a load.
---

## Symptom

After context compaction, the model had to call `ToolLoad` again for a tool it had already loaded in the same session.

## Cause

`loaded_tool_results` searched only tool calls made after the latest compaction boundary. Compaction hid earlier messages from the model but did not remove their tool-call records from the session store.

If the tool is already in the request and `ToolLoad` reports it as available, check the frozen loadable-tools reminder instead. It can still advertise the tool after the successful load has left visible history. A new `cua_js` runtime after an idle worker exit is separate: the tool survives but JavaScript bindings do not.

## Fix

Restore from successful assistant `ToolLoad` calls in the same conversation, including calls before the boundary. Recheck current tool availability and permissions; do not infer a load from a summary or from user text.

Keep the startup catalog and on-disk snapshot stable. Report archived loads separately in the new window; only current tool definitions and permissions authorize use. Rebind app handles after a worker restart rather than loading the same tools again.

## Verification

Run `cargo test --locked -p deepseek-code-core --test compaction a_compacted_session_calls`. The first post-compaction Responses request offers `ListDir` without another `ToolLoad`; the executor lists a fixture file, and the next request carries that filename in `function_call_output`. The fixture opens a persisted assistant segment, as the CLI does, so it checks delivery of the result as well as tool execution.

Check both request inputs: the startup catalog still lists `ContextSearch` and `ListDir`, but only `ListDir` is reported as previously loaded and offered directly. For a suspected restart, compare worker exit and startup timestamps with the compaction boundary rather than assuming compaction reset the runtime.
