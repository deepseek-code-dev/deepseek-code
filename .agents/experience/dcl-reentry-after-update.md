---
name: dcl-reentry-after-update
description: Linux app-server or ACP fails to start a turn after a rename update, or workers record a deleted executable path.
metadata:
  type: project
---

## Symptom

An already running app-server accepts `thread/start` but the first turn fails immediately with `spawn dcl: No such file or directory`. ACP returns -32603. A warm conversation can mask the problem until a settings change requires another child.

## Cause

On Linux, replacing the installed file by rename unlinks the image still running. `current_exe()` then includes the kernel's ` (deleted)` suffix. That is not an executable filename. A private worker launched from the running image can already be unlinked on its first lookup.

## Fix

Use `crates/core/src/executable.rs`. Capture `installed()` at CLI startup for public SDK launches, explicit restarts and durable paths. Resolve private, same-host launches at each exec hop with `private()` or `private_for()`; Linux `/proc/self/exe` pins the image but refers to the wrong process when another program performs the exec. Never persist that link. Keep the OS error and restart guidance for an absent or unusable installation.

## Verification

`cargo test --locked --no-fail-fast -p deepseek-code-cli --test sessions_misc --test worker_sessions replaced_executable -- --test-threads=2` uses isolated copies and local mocks. Check both SDK clients, a mid-approval steer followed by a forced resume, and both worker hops in a PTY. Compare executable inodes and recorded paths, not just the return code.
