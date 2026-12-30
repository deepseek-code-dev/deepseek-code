---
name: browser-login-frame-probe
description: Snapshot shows a login form but signInState is unknown or waitForAny misses the step in an identity iframe.
---

## Symptom

A visible identity form appeared in a snapshot but sign-in detection returned `unknown`. A top-level wait missed the frame or accepted an aria-hidden password from the next step.

## Cause

Cross-origin documents need isolated-world reads even when they share a renderer. A separate CDP session identifies a process boundary, not an origin boundary. A nonempty layout box alone does not show whether the field can receive input.

## Fix

Probe each visible document through its frame scope, without scrolling. Use the same field checks for sign-in state, snapshot annotations and credential waits. Use `frames:'all'` for discovery, then verify the application and identity origins and bind actions to the intended document. Restore the previous scope on cancellation.

## Verification

`cargo test --locked -p deepseek-code-browser-use-rs --test live_observe live_login_scoped_wait_and_inspection -- --ignored --exact` passed on macOS Chrome with nested different-port and different-site fixtures, including returned references, covered and aria-hidden fields, two-step sign-in and masked code values.
