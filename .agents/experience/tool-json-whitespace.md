---
name: tool-json-whitespace
description: Detect runaway JSON formatting across tool deltas without counting whitespace in file contents or rewriting normal replay.
---

## Symptom
An Edit argument can contain an extremely long run of whitespace between JSON tokens. Replaying the original argument string repeats that overhead on later model requests.

## Cause
Whitespace is legal both between tokens and inside a quoted string. Splitting input into deltas can separate an escape from its quote, and interleaved calls do not share JSON lexical state. Responses also repeats arguments as complete snapshots.

## Fix
Track quoting, escapes and consecutive structural whitespace per call. Inspect full argument snapshots independently. Only compact an anomalous valid JSON argument on the outbound copy, leaving strings, numeric spelling, duplicate keys, ordinary formatting, and the native compact window alone.

## Verification
`cargo test --locked -p deepseek-code-runtime --lib tool_json` covers interleaving, split escapes, mixed whitespace, string preservation and replay. `tool_json_whitespace_aborts_live_stream_and_recovers_only_once` also passed with local SSE fixtures for Responses, Chat and Anthropic; it checks that the malformed batch never runs and recovery is bounded.
