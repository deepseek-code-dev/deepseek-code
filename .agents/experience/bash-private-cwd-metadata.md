---
name: bash-private-cwd-metadata
description: A failed foreground Bash call in a batch exposes its private cwd state path in the model reply and stored tool output.
---

## Symptom

A Bash error includes `Metadata: {"__cwd_commit":…}` even when the command prints nothing. The exit code and error flag are correct.

## Cause

The shell attaches a pending cwd update for the batch. `execute_builtin_tool` serializes failures before the success path can take that field.

## Fix

Remove only the top-level `__cwd_commit` from a failed Bash result before serializing it. Do not filter rendered output or change which successful calls commit their cwd.

## Verification

Compare a loopback provider's tool results with the synthetic session's SQLite rows. Check that a failed command can still print the literal key on both streams, a successful sibling `cd` determines the next `pwd`, and an early pipe closure still returns partial output without an error.
