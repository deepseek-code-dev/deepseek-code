---
name: bash-credential-replay
description: Bash secrets can survive in a second argument copy, native Responses items, or escaped shell traces even when the visible command was masked.
---

## Symptom
Masking a Bash command in one view leaves credential-bearing arguments or shell traces in another view or on replay.

## Cause
Command execution and presentation share tool input until the tool loop separates them. Snapshots carry both decoded input and serialized arguments; Responses can replay native items instead. Shell output may be JSON with an error prefix and a hook suffix. Matching serialized bytes misses shell quoting and line boundaries.

## Fix
Keep execution input intact. Mask display copies and the returned post-hook result before preview creation. Decode the leading shell JSON, handle each stream and its copied literals together, preserve status fields and suffixes, and mask both argument representations plus native function calls by occurrence. Do not apply a global short-option password rule: PostgreSQL and Redis use `-p` for a port.

## Verification
Six isolated `tools::bash_credentials::tests` cases passed with `rustc --test` and cached regex/serde_json libraries. A separate `file_receipts` run passed for both copies of ApplyPatch diff rows with unchanged paths and rewind hashes. `cargo test --locked -p deepseek-code-runtime --lib bash_credentials` also selects the separate request trace and dual-protocol history tests; those were not part of the isolated run.
