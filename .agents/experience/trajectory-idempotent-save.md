---
name: Idempotent saves with compact and inline trajectory headers
description: An unchanged request advances the session revision when the old header is a blob reference and the incoming copy is inline.
---

## Symptom

Saving an identical request twice increments the shard revision and republishes its directory projection.

## Cause

In-place updates load previous request headers as content references to bound memory. A pending batch may inline the first occurrence of a header while referring to a different header by hash in the same row. Direct JSON equality then reports a change even though the request is identical.

## Fix

Compare rows in order. Skip matching compact rows. In a differing row, resolve only headers present inline in the incoming request and compare again. Discard this temporary row before moving on. Do not hydrate all previous requests or equate a missing blob with supplied content.

## Verification

Core `--test session_db projections_only_advance_and_identical_snapshots_leave_both_revisions_alone` checks the session revision and global data version. `--lib pending_snapshots_bound_repeated_headers_and_round_trip_changed_tools` covers 300 rows, mixed references and a changed tool definition.
