---
name: browser-disconnected-restart-reminder
description: A resumed session repeats a Browser binding or reports a foreign page as disconnected.
---

## Symptom

The first resumed request ended in an extra binding reminder although the previous Browser result already reported the same task with no open page. The stable-prefix diagnostic failed at `restart 2`.

## Cause

The old reminder compared status strings, including text recovered from arbitrary tool output. A saved task ID did not identify a live page or its owner.

## Fix

Do not infer Browser state from model history or append routine binding reminders, even after a cut. For explicit status, check the local controller and probe an existing owner lock without claiming it. Report a foreign owner's page as unknown.

## Verification

The runtime test `status_distinguishes_saved_binding_foreign_owner_and_local_activity` checks a saved binding with and without a controller, a foreign lock and a busy transition. The CLI diagnostic `restart_and_native_compaction_keep_deep_rule_without_browser_reminders` checks request contents across resume and compaction.
