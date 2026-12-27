---
name: vault-shared-management
description: A shared /vault panel shows credentials but hides Add, Edit and Delete and asks the user to lock all terminals first.
---

## Symptom

After reconnecting over SSH or opening another terminal, `/vault` could list credentials but ignored A, Enter, E and D. “Lock and unlock here to edit” meant disrupting other terminals.

## Cause

The shared agent outlives the original REPL. Both the panel and the agent treated only the live parent as a manager. Enabling the shortcuts alone would still leave Save and Delete denied.

## Fix

Keep the shortcuts visible. Before the first change in a non-owner panel, verify the master password locally and keep only a zeroizing proof for the lifetime of the panel. The agent verifies that proof against its fresh socket ID and the kernel-reported client PID on each save or deletion. Do not cache the derived key, replace the agent or grant a PID permanent rights. Cancellation returns to the list. Recheck the selection after verification.

## Verification

On Linux, `cargo test --locked -p deepseek-code-vault --lib -- shared:: automatic_unlock` and `cargo test --locked -p deepseek-code-cli --bin dcl vault_panel::` passed. The process tests covered a live and an exited owner, denied writes, correct and incorrect passwords, reopening and revocation. Two `drive_dcl.py` runs on the same temporary data directory exercised the original REPL and a fresh tmux terminal after it exited. The second terminal added and renamed a credential, cancelled deletion, reopened the panel, verified again, deleted with Y and locked with L. The next `/vault` asked for unlock. Captured screens contained no unmasked fixture values.
