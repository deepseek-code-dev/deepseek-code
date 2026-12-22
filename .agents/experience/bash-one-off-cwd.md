---
name: bash-one-off-cwd
description: A later Maven invocation uses a sibling project's saved shell directory and emits a reactor error on stdout.
---

## Symptom
A module builds in one command but a later `mvn -pl` cannot find it after parallel commands in different projects.

## Cause
Foreground calls in one batch start from a common snapshot. A successful `cd` can determine the next batch's directory. An unchanged saved directory normally isn't printed, and Maven can emit directory diagnostics on stdout rather than stderr.

## Fix
Use the per-call `cwd` relative to the workspace root for independent subprojects. It overrides the saved and batch directories without committing a new one. Distinguish `start_cwd` from a persistent `cwd` change and recognize Maven directory diagnostics on both streams.

## Verification
`cargo test --locked -p deepseek-code-runtime --lib -- bash_one_off_cwd_is_scoped maven_directory_notice` checks Brush and Bash, a conflicting batch snapshot, rejected symlink escapes, the next foreground launch directory and Maven's stdout/stderr diagnostics.
