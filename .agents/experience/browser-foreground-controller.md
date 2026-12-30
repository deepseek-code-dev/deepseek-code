---
name: browser-foreground-controller
description: Browser reports a competing dcl process in the same interactive session after unlocking Vault.
---

## Symptom

A worker opens a page, then the next direct turn after `/vault` cannot use it. Both turns have the same task ID.

## Cause

The native controller and lock are process-local. The foreground worker acquired them, but Vault-authorized turns ran in the terminal. A saved task ID did not transfer the controller. An idle worker could also exit with the page.

## Fix

Keep the controller in the interactive terminal. After foreground admission, route approved Browser calls and fixed origin checks back over that turn's grant stream, without lending Vault access. Do not fall back to local execution on a lost reply. A standalone worker with a live page is not idle.

## Verification

The old executable failed the terminal ownership check. In an isolated PTY with a loopback model, the new worker opened a blank page through Browser, the terminal held the lock, and a direct read after unlocking an empty test Vault returned the original random page marker with `ensure_page:false`. See CLI manual check I65d and the runtime Browser frontend tests.
