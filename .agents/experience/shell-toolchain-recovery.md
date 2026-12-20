---
name: shell-toolchain-recovery
description: Repeated rustup no-default and missing-component failures in bypass despite an existing working toolchain.
---

## Symptom

Rust tools work in a configured command and fail again in a later Bash call. Some failures say no default is configured; others say a component is missing for the selected toolchain.

## Cause

The shell starts a new process for every command. Foreground directory tracking does not persist exports. An executable missing from PATH, a wrong toolchain and an absent dependency are distinct.

## Fix

Guide bypass to check PATH and active toolchain, reuse or repair existing tools, and install only necessary trusted user-local dependencies within scope. On rustup diagnostics check home, overrides and components; repeat the required environment per command rather than changing global defaults.

## Verification

Core `deep_confirmation_rule_matches_each_permission_mode_and_host` checks the bypass-only policy. CLI `rustup_recovery_notice_only_uses_failed_stderr` covers both diagnostics, ignores stdout and suppresses duplicates. `missing_command_reminder` checks the executing shell and resume.
