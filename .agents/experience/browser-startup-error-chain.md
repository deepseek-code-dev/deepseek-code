---
name: browser-startup-error-chain
description: A failed native Browser call shows only a disconnected task binding instead of the display, profile or session error.
---

## Symptom

The compact tool result says the task is bound but has no connected page. The reason Chrome could not start is absent.

## Cause

The ordinary builtin formatter uses the outer error's Display text. Adding binding context to an anyhow error hides its inner cause there, even when a diagnostic log can show the whole chain.

## Fix

At Browser startup only, put the cause chain before the binding in the outer message. Use fixed wording for protected calls. Check the display and named profile together before looking for Chrome.

## Verification

`browser_startup_causes_reach_model_before_binding` exercises `run_builtin` and `finish_builtin` in an isolated process with no display, a locked profile, both blockers, a missing CLI session and Vault failures. Check the text returned to the model, not the debug representation of the error.
