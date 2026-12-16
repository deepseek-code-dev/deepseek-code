---
name: compaction-visual-fixture-git
description: Visual replay tests can read the parent repository's Git reminder instead of the summary when TMPDIR is inside the checkout.
---

## Symptom

Both PNG replay and visual recovery pass the typed-image request checks but fail `last().unwrap()["content"]` assertions for `VISUAL_FINDING`.

## Cause

The fixture uses a temporary directory as its workspace. Inside the checkout, Git discovers the parent repository. Model history can then append a `compaction_git` row after the summary, so the final row is not the visual finding.

## Fix

For these non-repository fixtures, set `GIT_CEILING_DIRECTORIES` to the physical temporary root for the test command only. Use Cargo so the test threads inherit the project's stack size.

## Verification

With `TMPDIR` under the checkout both assertions failed. Both passed without code changes using `TMPDIR="$(pwd -P)/temp" GIT_CEILING_DIRECTORIES="$(pwd -P)/temp" RUST_MIN_STACK=33554432 cargo test --locked -p deepseek-code-core --test compaction -- --exact compaction_history::replay_preserves_the_visual_finding_for_both_png_encodings compaction_history::visual_recovery_preserves_the_image_or_retains_active_history --test-threads=2`.
