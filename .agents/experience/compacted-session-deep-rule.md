---
name: compacted-session-deep-rule
description: A notification after compaction drops the Deep confirmation rule although provider effort and permission mode did not change.
---

## Symptom

The first request of a wakeup can replace the developer item instead of extending the previous response. The missing text is the Deep confirmation rule, not the provider effort field.

## Cause

The engine saved the host's optional reasoning mode before resolving it. When absent, it classified the first visible user string again on each turn. After compaction that string could be a summary or the notification itself.

## Fix

Resolve the prompt mode in `SessionRequestOptions::for_turn`, before applying a boundary, and save the resolved value. Use it on ordinary and automatic turns with the same effort unless the host supplies a mode. Continue selecting the permission rule from the live host; do not freeze permission decisions.

## Verification

`cargo test --locked -p deepseek-code-cli --test diagnostics stable_prefix::` exercises real processes against HTTP and WebSocket fixtures. `notification_after_mid_turn_compaction_keeps_the_new_prefix` checks that the wakeup continues the final response after a native cut. `binding_and_deep_rule_survive_restart_and_native_compaction` checks the rule across process restarts.
