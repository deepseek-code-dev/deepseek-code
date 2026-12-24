---
name: write-receipt-replay-prefix
description: A follow-up Responses WebSocket request sends the full history with input_changed after native writes despite an unchanged system prompt and tools.
---

## Symptom
After many incremental requests, a new turn on the same connection resends the full input. The first changed item is a user reminder beginning with `Direct file writes` in the last request of the earlier turn. No compaction took place.

## Cause
The live loop appended these receipts to the conversation but not to the anchored host context. Rebuilding from history omitted them. A receipt could also carry an index of another project's Experience files, whose visibility depends on live permissions.

## Fix
Keep the bounded receipt and project save hint with the original tool batch using the existing anchored reminder helpers. State their turn scope and keep resetting the live write tracker. For another project's Experience, save only a fixed pointer to its folder with the receipt. Its entries depend on live permissions, and showing them once without saving them changes the prefix of the next turn. Do not infer missing receipts from untrusted command text or a workspace diff.

## Verification
Compare adjacent main records using `inspect_dcl.py requests SESSION --prefix-diff A B --json` and check `full_reason` separately from completion or cache usage. `cargo test --locked -p deepseek-code-cli --test diagnostics --test tools_cli -- write_receipt` covers incremental WebSocket wake-up after two ApplyPatch calls, HTTP replay after restart, and Chat/Anthropic prefixes after a native shell write. These checks demonstrate input reuse, not provider billing.
