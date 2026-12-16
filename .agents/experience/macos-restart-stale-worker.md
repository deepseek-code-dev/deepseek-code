---
name: macos-restart-stale-worker
description: macOS /restart loads a replacement dcl but the next request still comes from the old persistent engine.
---

## Symptom

After an atomic same-path update and `/restart`, the terminal restores the right history. The next model request nevertheless uses the pre-update engine, even when both programs report the same release version.

## Cause

The frontend exec and the persistent worker have separate lifetimes. An old worker can pass readiness and protocol checks. Reading the installation path twice identifies the replacement file twice, not either running worker process.

## Fix

At local restart handoff, use the kernel's loaded Mach-O UUID for the frontend, supervisor and engine. The released CLI already transfers the binding generation; no identity field from the old worker is necessary. Reserve idle admission using existing locks, request shutdown of the observed generation, and confirm both PIDs exited before creating its successor. When admission or background work prevents this, leave the worker alone and do not auto-continue.

## Verification

See the macOS same-path update scenario in `docs/cli-regression-tests.md`. In an isolated PTY, match the loopback mock's peer port to the engine's TCP socket, then check both loaded executable inodes. Exercise both old-frontend restart paths and a second replacement by an identical build. Neither frontend output nor a changed on-disk inode proves that the next request switched engines.
