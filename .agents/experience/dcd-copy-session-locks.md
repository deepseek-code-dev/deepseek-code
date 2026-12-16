---
name: dcd-copy-session-locks
description: A copied DCD test profile with global.db aborts during setup with os error 2 before Database initialized, although the original starts normally.
---

## Symptom

Launching the macOS release against a partial copy of a test profile fails in Tauri setup with `No such file or directory (os error 2)`. The application log stops between orchestration setup and SQLite initialization.

## Cause

An existing `global.db` is paired with `state/locks/session/.initialized`. The file contains the store UUID, not a disposable runtime lock. A copy omitting `state/locks` is incomplete even when SQLite itself passes integrity checks.

## Fix

For a stopped fixture, copy the matching `state/locks` tree from the same snapshot alongside the databases and data. Compare the marker with the read-only `deepseek_code_store_identity.store_uuid` before launching. Do not create a blank marker, use another profile's marker, or copy a live database as separate files.

## Verification

With the marker missing, creating an empty `state` directory alone still failed. Restoring the original fixture's lock tree made the UUID comparison pass; the same DCD release initialized its database and displayed the fixture project. The default profile independently passed `PRAGMA integrity_check` and opened its existing conversations.
