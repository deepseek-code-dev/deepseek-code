---
name: vault-foreground-unlock
description: A foreground Brush or Browser loses a passphrase Vault unlock after SSH reconnect, or a compound shell command hides the failure.
---

## Symptom

The terminal can list a passphrase Vault, but a worker or sandboxed Brush cannot use that unlock. If `dc-vault get` fails in a command substitution, the outer command can even send a request with an empty credential.

Another open REPL can keep dispatching to its worker after the first REPL unlocks. Sharing from a thread in that REPL stops working when the user disconnects. A failed `dc-vault list` followed by a successful shell command can look like a successful search with no credentials.

Even a direct prompt on an interactive SSH TTY could get “Vault requires a local foreground Brush call” from `dc-vault status` before unlocking. This was not evidence of an unsupported terminal or of a locked Vault.

A failed direct `dc-vault status --json` could say the lock state was unknown but send no separate recovery reminder to the model. Later, the same worker route could repeatedly suggest unlocking even after the user had unlocked a different foreground context.

## Cause

The key cache in `crates/vault/src/storage.rs` is deliberately process-local: a socket locator cannot restore a key after its owner exits. `Session::uses_worker` selects the persistent worker when the session has no local MCP manager. Even a local engine can launch a fresh `dcl brush` under the OS sandbox; a Tokio task-local cannot cross that process boundary.

When `available_to_frontend()` is false, an interactive request can take the worker path. A Brush call without a Vault capability fails before it can query lock state. An authorized call against a locked Vault is a separate case.

The tool loop deliberately skips `status` in the credential precheck so an authorized caller can still see `locked`. A generic shell failure did not carry the missing capability through to recovery.

## Fix

Report `lock state unknown` for missing access in `brush_shell/vault_builtin.rs`. In the tool loop, distinguish a verified worker route (`VAULT_WORKER_ROUTE`) from missing foreground access (`VAULT_CONTEXT_UNAVAILABLE`). Neither proves the Vault is locked. Recognize the previous host reminder across turns, without storing query arguments or secret values. Keep worker authorization unchanged and reserve `VAULT_LOCKED` for a confirmed lock.

Use a local engine for Vault-enabled interactive turns. When unlocking an already-open session, attach the local MCP manager and its registry together. Carry a weak foreground capability across Brush tasks. For Unix sandboxed Brush, pass a private socketpair through otherwise unused stdin, restore null stdin before user code and keep the duplicate close-on-exec. The parent resolves only the requested fields and masks output before capture. Failed `get` substitutions emit an invalid reference so external launch fails closed. Never export a passphrase or master key.

On macOS and Linux, the interactive `/vault` transfers only the derived key through a private socketpair to a detached same-executable agent. Remove the REPL's cached key so all shared frontends, including the original, lose access on lock. Only `Vault::frontend` discovers the agent; `Vault::open` stays process-local. Recheck the user, executable and canonical database per connection and enabled/expiry per use. Only the original live parent can edit without [panel verification](vault-shared-management.md). Lock even if the database becomes unreadable, and retire the old agent on the first connection after binary replacement. Never unlock a stale peer into the local cache. Track actual Vault errors per Brush script instead of parsing stderr or relying on the final command's exit status. An `exists` miss remains a normal condition.

For a direct foreground status query without a capability, tag the failed Brush result with `StatusWithoutAccess` before converting it to text. Reuse `Fault::VaultContext` for the next user reminder without rewriting the shell result. Do not match stderr or treat an authorized `locked` result as an execution error.

## Verification

`vault_worker_route_stops_repeated_unlock_advice` passed on Linux with an isolated worker fixture, including the saved reminder and mismatched ownership cases. The fixture creates a session before publishing control files and uses one data root for both processes, so layout initialization does not move those files. This check does not exercise a live SSH unlock.

`vault_status_without_access_reminds_once_after_the_real_brush_failure` and `vault_status_with_access_reports_locked_without_a_recovery_notice` passed with embedded Brush. The core test runner has no `dcl brush` subprocess role; use an isolated in-process executor for these tests. Local OpenAI Chat and Anthropic mocks saw one reminder after the failed query, none for simulated error text, and no duplicate for the next failed status query.

`vault_status_distinguishes_missing_access_from_a_locked_vault` checks both cases. With an isolated passphrase Vault, a mock model and an SSH-like tmux terminal, H4a item 13 reproduced the ambiguous error on the old release. The fixed release denied status and list without disclosing metadata, returned unlocked status and demo field names after `/vault`, then denied again after locking. Neither terminal nor model captured the fixture secrets.

On macOS, `../dev-support/deepseek-code/vault-20261215/verify_vault_refs.py agent` created a multi-field fixture, unlocked it via `/vault` in another interactive process and used a loopback model under the default sandbox. Direct and substituted references produced two correctly authenticated curl requests. Missing fields in both forms produced zero requests. The fixture values were absent from captured terminal output, model requests and inspected files. See H4a in `docs/cli-regression-tests.md`.

`python ../dev-support/deepseek-code/vault-20261215/verify_vault_shared.py target/debug/dcl` used independent macOS tmux terminals with simulated SSH variables. After all REPLs exited, a new terminal used Brush and a mock Browser without reopening `/vault`. A foreign executable, standalone status and an opted-out terminal could not share. Lock, agent death and replacing a private CLI copy each required a new unlock. Wait for the idle editor and its status row before pasting the next command, not just the turn's completion line.
