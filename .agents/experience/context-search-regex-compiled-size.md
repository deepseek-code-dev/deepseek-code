---
name: context-search-regex-compiled-size
description: ContextSearch distinguishes invalid syntax from the compiled regex budget; bounded Unicode repetitions can be expensive even for a short query.
---

## Symptom
ContextSearch used to report `Invalid or oversized ContextSearch regex` for `(?s).{0,180}model-tool.{0,250}` even though the query is well under 512 bytes.

## Cause
Repeating Unicode wildcards expanded the compiled program beyond the old 256 KiB budget. Reducing the hit count does not affect compilation.

## Fix
Allow 1 MiB for the compiled regex, keep the 512-byte query and 512 KiB DFA limits, and distinguish `CompiledTooBig` from invalid syntax. When only the surrounding text is needed, search for the literal `model-tool`; the tool already returns excerpts.

## Verification
`cargo test --locked -p deepseek-code-core --lib context_search_compiles_bounded_unicode_wildcards_and_distinguishes_errors` checks the original regex against a multilingual message and distinguishes `[` from `(?s).{0,100000}`.
