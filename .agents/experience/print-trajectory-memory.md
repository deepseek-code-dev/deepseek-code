---
name: Long print turns retain request headers and completion mirrors
description: Diagnose cumulative anonymous RSS with recorded mock turns; separate live heap from glibc free arenas.
---

## Symptom
RSS rose even after successful compactions in long `dcl --print` runs with repeated Read results.

## Cause
Each pending trajectory snapshot owned the same tools and system context. Terminal duplicate suppression kept full outputs in two maps. Multi-threaded glibc arenas retained freed request buffers. Disabling recording, switching from WebSocket to HTTP or dropping opaque reasoning did not stop growth.

## Fix
Share content-addressed trajectory headers until storage, hydrate the latest completed snapshot for compaction, compare prior request accounting without expanding all old headers, and keep digests for terminal mirrors. Limit default glibc arenas and periodically return unused pages.

## Verification
Run `python3 -I scripts/test-print-memory.py target/release/dcl` on Linux. Compare request 50 and 300 at known body sizes and check successful compactions, not just attempted calls. `pending_snapshots_bound_repeated_headers_and_round_trip_changed_tools` checks exact restoration across a tool change and repeated saves.
