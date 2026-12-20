---
name: context-search-original-arguments
description: Recover a script or command after compaction without exposing PreToolUse edits or host-supplied input.
---

## Symptom
ContextSearch found a tool result but missed a helper defined only in the Browser script that produced it.

## Cause
The search index had no source for arguments. The tool call row records execution input, which can differ from the model's response. A provider call ID alone is not unique across requests, and a fork can remap the block ID.

## Fix
Match the stored response block to the linked request and tool occurrence, and index redacted argument values in separate chunks. Do not fall back to execution input. Either the response or the link may arrive last. Resume by both occurrence and part so a page ending between the result and the arguments does not repeat the result.

## Verification
`cargo test --locked -p deepseek-code-core --lib context_search` covers pre-compaction Browser text, missing and changed links, sensitive arguments, forks and mixed pages. `cargo test --locked -p deepseek-code-cli --test tools_cli context_search` exercises a real Read hook in print and SDK sessions: only the rewritten file exists, yet the input excerpt contains only the original path.
