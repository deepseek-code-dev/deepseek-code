---
name: native-compaction-user-attachments
description: Restore missing user-role host blocks beside a Responses compaction window, not inside its display message.
---

**Symptom:** A rendered boundary appears to carry the environment or skill catalog, but the next Responses request omits it. Blindly appending everything can duplicate provider-preserved user parts.

**Cause:** Responses sends the returned native items verbatim instead of sending the boundary row's display text. A compact-time Session index and a first-turn Session path reminder are different attachments.

**Fix:** Render fixed host context and the example reply on the main send copy before the native window. Never deduplicate this prefix against unmarked provider items: a user can quote the catalog. Keep the initial Session location out of the dynamic boundary reminders and preserve compact-time Session index placement. Resolve task hooks before normalization and include them on the disposable compaction rows so native and recovery requests see the same task.

**Verification:** `memory_native_boundary_keeps_the_index_and_opaque_items` checks the exact native items, one fixed catalog, its verbatim user quote, and one current index. `pressure_fallback_summarizes_only_the_cut_and_preserves_explicit_input` checks the first task hook in both the native cut and its text fallback.
