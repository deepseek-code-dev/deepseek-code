---
name: dcl-reentry-after-update
description: After a Linux binary replacement, app-server or ACP cannot start a turn, workers record a deleted path, or /vault reports os error 2 after unlock.
metadata:
  type: project
---

## Symptom

An already running app-server accepts `thread/start` but the first turn fails immediately with `spawn dcl: No such file or directory`. ACP returns -32603. A warm conversation can mask the problem until a settings change requires another child.

An existing REPL may also report `Vault: No such file or directory (os error 2)` after master-password entry despite an existing `vault/credentials.db`.

## Cause

On Linux, replacing the installed file by rename unlinks the image still running. `current_exe()` then includes the kernel's ` (deleted)` suffix. That is not an executable filename. A private worker launched from the running image can already be unlinked on its first lookup.

`crates/vault/src/shared/agent.rs` starts the passphrase agent using the frontend's `current_exe()` after unlock. Check the terminal frontend's `/proc/<pid>/exe`, not just the worker's. A missing Vault capability in Brush is a separate signal and does not establish lock state.

## Fix

Use `crates/core/src/executable.rs`. Capture `installed()` at CLI startup for public SDK launches, explicit restarts and durable paths. Resolve private, same-host launches at each exec hop with `private()` or `private_for()`; Linux `/proc/self/exe` pins the image but refers to the wrong process when another program performs the exec. Never persist that link. Keep the OS error and restart guidance for an absent or unusable installation.

For Vault, restart the affected frontend with `/restart` or `Restart(auto_continue=true)` to load the installation, then unlock locally in `/vault`. Keep the same-image checks intact; do not transfer an existing unlock across versions or recreate the database.

## Verification

`cargo test --locked --no-fail-fast -p deepseek-code-cli --test sessions_misc --test worker_sessions replaced_executable -- --test-threads=2` uses isolated copies and local mocks. Check both SDK clients, a mid-approval steer followed by a forced resume, and both worker hops in a PTY. Compare executable inodes and recorded paths, not just the return code.

On Debian the live frontend's old path ended in ` (deleted)` and did not resolve. After automatic restart, frontend and both worker processes matched the installed device and inode. With `drive_dcl.py --mock-provider` and a separate throwaway data directory, the installed CLI created a passphrase Vault, entered the shared credentials panel, locked, unlocked back into that panel and locked again. This verifies the agent startup path, not access to the user's credentials.
