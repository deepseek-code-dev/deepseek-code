---
name: vault-foreground-unlock
description: Keep a passphrase Vault usable after /vault unlocks it in an interactive CLI that normally runs turns in a worker.
---

## Symptom

The terminal can list a passphrase Vault, but an engine in another process cannot use that unlock. Testing the panel and the engine separately misses this boundary.

## Cause

The key cache in `crates/vault/src/storage.rs` is deliberately process-local. `Session::uses_worker` selects the persistent worker when the session has no local MCP manager. A front-end unlock alone does not change who executes the next turn.

## Fix

Use a local engine for Vault-enabled interactive turns. When unlocking an already-open session, attach the local MCP manager and its registry together. Check the foreground capability on each turn; never copy a passphrase or key into the worker environment or session files.

## Verification

On macOS, created a fake Basic entry with `dcl vault add`, started a separate interactive `dcl` using the same isolated data directory, then unlocked via `/vault`. A loopback mock model loaded `VaultList` and `VaultRequest` and saw only metadata. Refusal and an out-of-scope URL produced zero connections. After changing the entry to Auto, two requests started TLS without another confirmation and failed closed on an invalid peer. The generated username, password and passphrase were absent from captured terminal output, model requests and the inspected data files. See H4a in `docs/cli-regression-tests.md`.
