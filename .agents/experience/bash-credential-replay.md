---
name: bash-credential-replay
description: Bash secrets can survive in a second argument copy, native Responses items, or escaped shell traces even when the visible command was masked.
---

## Symptom
Masking a Bash command in one view leaves credential-bearing arguments or shell traces in another view or on replay.

## Cause
Command execution and presentation share tool input until the tool loop separates them. Snapshots carry both decoded input and serialized arguments; Responses can replay native items instead. Shell output may be JSON with an error prefix and a hook suffix. Matching serialized bytes misses shell quoting and line boundaries.

Node's inspected arrays, form `type`/`value` pairs and labeled OTP logs need not contain a `password=` assignment. Browser-only guards never see a script run through Bash.

## Fix
Keep execution input intact. Mask display copies and the returned post-hook result before preview creation. Decode the leading shell JSON, handle each stream and its copied literals together, preserve status fields and suffixes, and mask both argument representations plus native function calls by occurrence. Do not apply a global short-option password rule: PostgreSQL and Redis use `-p` for a port.

Match login context or an email account before masking a pair, and require verification labels rather than suppressing arbitrary numbers, `key` or `code`.

## Verification
The `bash_credentials` filter in `cargo test --locked -p deepseek-code-runtime --lib` passed nine module cases plus split request arguments and dual-protocol history before preview. Fixtures include inspected arrays, escaped quotes, reversed password fields, repeated literals across streams, native Responses and unrelated test counts.
