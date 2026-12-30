---
name: tool-image-aging-prefix
description: A single old screenshot disappears at an assistant step boundary and invalidates the cached prefix.
---

## Symptom
Long tool loops lose a large cached prefix despite no new screenshot or compaction.

## Cause
The normal request builders applied a step cutoff in addition to the image budget. Even one omission rewrites everything from the first changed item for prefix caching.

## Fix
Apply age only during compaction. Replay count and byte evictions in order on ordinary requests so an omitted image never comes back when another is appended.

## Verification
Runtime `image_context::age_tests::sparse_screenshots_expire_only_during_compaction` checks serialized prefixes through 49 steps and compaction for Responses, Chat and Anthropic. Native window tests cover mixed budgets and restart.
