---
name: toolscript-saved-output
description: ToolScript cannot use workspace-only fs to parse a Saved tool result outside the workspace.
---

## Symptom
`JSON.parse(fs.readFileSync(path, 'utf8'))` fails with `escapes the workspace directory` for a saved tool result, even with full access. Ordinary Read adds line numbers to text.

## Cause
QuickJS enforces its own workspace boundary. Large tool results live in the runtime cache outside that boundary. A path in a preview alone cannot prove ownership: another tool can print the same note.

## Fix
Use `JSON.parse(await tools.read_output(path))` for saved JSON. The shortcut invokes Read with `saved_output: true` and returns unnumbered UTF-8 text up to 1 MiB. Check the bound session's producing call, the expected content digest and the cache path without following links. Stored base64 projections use `data/cache/tool-outputs/<session digest>`; ordinary previews use `cache/tool-outputs`. Bash streams and cut search groups need digests recorded before truncation. Keep `fs` workspace-only.

## Verification
`cargo test --locked -p deepseek-code-cli --test tools_cli toolscript_saved_output` recovered the omitted JSON field after resume and refused the same path in a different session. `cargo test --locked -p deepseek-code-toolscript --lib node_compat_pure_apis_and_sandboxed_fs` checked sandbox hints. Runtime tests under `saved_output::tests` covered search and projection recovery, Bash streams, forged notes, modified files, links, oversized results and no edit grant. `namespaced_nested_read_uses_normal_permissions` and `toolscript_shortcuts_follow_settings_not_load_order` checked permission denial and shortcut visibility.
