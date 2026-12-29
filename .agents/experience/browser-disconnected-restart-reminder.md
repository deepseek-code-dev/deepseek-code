---
name: browser-disconnected-restart-reminder
description: A resumed session repeats the same disconnected Browser binding before any context cut.
---

## Symptom

The first resumed request ended in an extra binding reminder although the previous Browser result already reported the same task with no open page. The stable-prefix diagnostic failed at `restart 2`.

## Cause

An empty in-memory controller reported “not connected”, but after restart a saved binding without a controller reported “not connected here”. History comparison correctly compares the complete status, not just the task ID.

## Fix

Use one disconnected status for both cases. Keep busy, connected and unbound states distinct and keep the reminder after a context cut.

## Verification

The runtime test `disconnected_binding_survives_restart_but_not_a_state_change` compares the same saved binding with and without a controller and detects a busy transition. `binding_and_deep_rule_survive_restart_and_native_compaction` passed with the local HTTP and CDP fixtures: no duplicate on resume; reminder present after compaction.
