---
name: bash-git-diff-preview
description: Preserve file and hunk coverage in long Bash Git diff previews without changing saved output or miscounting omissions.
---

## Symptom

A complete Git patch is saved, but the model sees the first and last bytes only. A review can miss every change in a middle file even when the patch fits the shell capture limit.

## Cause

The model preview budget is separate from the capture and disk limits. A single head/tail cut has no notion of file boundaries. Counting the formatted preview as visible source also counts synthetic notices and can double-count repeated lines.

## Fix

For complete Bash stdout with a Git header and matching patch metadata, reserve file headings first, then hunk headings when affordable. Share the remaining bytes across sections. Map only verbatim bytes to their original offsets in `git_diff_preview::preview`; keep the saved stream and ordinary disabled/partial-capture paths unchanged.

## Verification

`cargo test --locked -p deepseek-code-core --lib bash_git_diff` covers saved-file equality, omitted bytes, budget overflow, unrelated output and opt-out. Replaying a 30,211-byte stdout sample through the Rust preview with a 12,000-byte body budget retained 6/6 file headers and 20/20 hunk headers, versus 1/6 and 7/20 in the original model request. Every reported source span matched the input bytes.
