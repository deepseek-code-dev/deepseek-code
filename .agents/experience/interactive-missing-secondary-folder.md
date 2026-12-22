---
name: Interactive startup with a missing saved secondary folder
description: A valid dcl launch directory fails during create intent because a trusted secondary project root was removed.
---

## Symptom

`Creating CLI session: create intent failed` names an absent path other than the current directory. The error mentions SQLite but has no extended code. The same failure can occur only on Agent delegation, after interactive launch has warned about omitted roots.

## Cause

Opening a registered project validated all saved roots before creating the session. A missing secondary root aborted startup. Ordinary Agent creation also reopened the project strictly, before inheriting the parent's additional folders. Forks already carried the restriction.

## Fix

For a new interactive session, omit only genuinely missing, previously trusted secondary folders. Validate the remaining roots and primary identity, then publish a session-local exclusion snapshot with the original project ID. Keep project settings and older sessions unchanged. Do not treat a broken link, a redirected path, an untrusted root or an explicit invalid launch argument as a missing secondary directory.

## Verification

For an ordinary child, resolve the parent's saved exclusions in the creation transaction, only for the same registered project. `interactive_launch_excludes_only_missing_saved_roots_across_workers_and_forks` checks child creation, execution locks and selection both before and after the missing directory is recreated. A fresh interactive launch can use the recreated folder; the child still cannot.

In a Linux PTY with an isolated data directory, save one primary and two trusted secondary folders, one absent. The old CLI exits. The candidate names the missing path, receives a local mock reply, and shows a reachable worker in `/status`. The model request contains the surviving secondary but not the missing one. All three project rows remain; only the new session has an exclusion. A new `--print` invocation still fails on the absent path.
