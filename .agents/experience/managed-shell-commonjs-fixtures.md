---
name: managed-shell-commonjs-fixtures
description: Managed shell tests time out waiting for PID, output or owner readiness when TMPDIR is inside a type-module checkout.
---

## Symptom

Several Linux `tools::background_shell` tests time out waiting for `owner-ready.json`, the foreground PID, or the first log stream. The gated writer's last task snapshot shows Node exiting early with `require is not defined`.

## Cause

The tests write CommonJS fixtures as `.js` files below `TMPDIR`. When this is a directory inside the repository, Node inherits `"type":"module"` from the repository's `package.json` before it can write the readiness marker. Isolating Git discovery and `HOME` does not change Node's package scope.

## Fix

For these compiled tests only, use a new private directory below `temp/` for `TMPDIR`, put a `package.json` containing `{"type":"commonjs"}` in that directory and remove the fixture afterwards. Do not change the repo's package type or increase the readiness deadline.

## Verification

With the same Linux runtime test binary, all six timeout cases failed with isolated HOME, TMPDIR and Git ceiling but no package override. Adding the private manifest and running only those cases with `--exact --test-threads=2` passed all six: the gated writer, foreground promotion failure, managed shell cancellation and three shared-descriptor owner-loss cases. See `../dev-support/deepseek-code/session-a40e036c/README.md`.
