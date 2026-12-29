---
name: vault-mid-turn-access
description: A foreground turn loses Vault access after a steer near compaction, but the model still sees advice to unlock or reload the Vault guide.
---

## Symptom

An initially authorized terminal request gets `VAULT_NEEDS_USER_MESSAGE` after more user input. History compaction can appear to be the cause, and unlocking the Vault does not restore this turn's capability.

## Cause

Reloading history on the same executor preserves the current capability. `restrict_vault_after_input` revokes it for new mid-turn requests, not for a host task notification. Automatic follow-ups and overflow retries start without the original grant. A saved skill snapshot is not a grant.

## Fix

Record the reason for restriction separately from the capability. At revocation replace any pending unlock reminder with a one-time explanation. Check the restriction before both invoking and recalling the bundled guide. Do not restore access from history or ask for an unlock to fix missing authorization.

## Verification

`vault_steer_cannot_inherit_or_grant_foreground_access` exercises task notification, history reload, typed steer, stale lock advice, recall and repeated denial. `vault_guard_distinguishes_context_from_a_local_lock` and `vault_worker_route_stops_repeated_unlock_advice` cover other routes. Linux runtime tests passed without using a real credential store.
