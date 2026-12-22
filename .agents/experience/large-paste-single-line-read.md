---
name: large-paste-single-line-read
description: Read cannot page through a minified pasted JSON document using ordinary line offsets.
---

## Symptom
A saved paste is outside the workspace, or even Read with limit=1 exceeds the text budget for a single large JSON line.

## Cause
The reference names a durable file, not a tool-output cache entry. Ordinary line ranges cannot split a physical line larger than the Read budget.

## Fix
Grant read access only to canonical attachment files under data/pasted-text, not the directory or writable paths. Wrap long attachment lines into UTF-8-safe 4096-byte rows for ranged Read, leaving original bytes on disk. ContextSearch follows saved user references with a bounded cursor, not arbitrary paths from search input.

## Verification
`cargo test --locked -p deepseek-code-runtime --lib -- context_search_large_paste saved_tool_outputs_are_read_only_from_an_unrelated_workspace` passed three cases: read first and last rows of a 683 KB paste while denying Write, search after compaction without following symlink or foreign references, and resume across a UTF-8 page boundary.
