---
name: skill-discovery-macos-tempdir
description: The real-directory skill discovery assertion on macOS compares a /var fixture path with its canonical /private/var spelling.
---

## Symptom

`runtime_discovery_lists_data_dir_skills_with_the_real_directory` finds the right skill and renders its arguments but fails the directory substring assertion on macOS.

## Cause

`tempfile` preserves the spelling of `TMPDIR`. The skill renderer displays that path, while the fixture canonicalizes the expected directory. On macOS `/var` is a symlink to `/private/var`, and the test's separator normalization does not collapse the two spellings.

## Fix

For this test, pass a physical, non-symlinked temporary root to the test process only. Do not change skill directory selection or rewrite user paths to satisfy the fixture.

## Verification

The same assertion failed with the default `/var` temporary directory in both a pre-change core test binary and the current one. With the current binary, setting `TMPDIR` to a physical directory under the checkout's `temp/` passed the exact test without source changes. To reproduce: `mkdir -p temp && TMPDIR="$(pwd -P)/temp" GIT_CEILING_DIRECTORIES="$(pwd -P)/temp" cargo test --locked -p deepseek-code-core --lib -- --exact skills::discovery::tests::runtime_discovery_lists_data_dir_skills_with_the_real_directory`.
