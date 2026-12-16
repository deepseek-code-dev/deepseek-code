---
name: vault-foreground-unlock
description: A foreground Brush or Browser cannot use a passphrase Vault unlocked in this or another local terminal, or a compound shell command hides the failure.
---

## Symptom

The terminal can list a passphrase Vault, but a worker or sandboxed Brush cannot use that unlock. If `dc-vault get` fails in a command substitution, the outer command can even send a request with an empty credential.

Another open REPL can keep dispatching to its worker after the first REPL unlocks. A failed `dc-vault list` followed by a successful shell command can look like a successful search with no credentials.

## Cause

The key cache in `crates/vault/src/storage.rs` is deliberately process-local. `Session::uses_worker` selects the persistent worker when the session has no local MCP manager. Even a local engine can launch a fresh `dcl brush` under the OS sandbox; a Tokio task-local cannot cross that process boundary.

## Fix

Use a local engine for Vault-enabled interactive turns. When unlocking an already-open session, attach the local MCP manager and its registry together. Carry a weak foreground capability across Brush tasks. For Unix sandboxed Brush, pass a private socketpair through otherwise unused stdin, restore null stdin before user code and keep the duplicate close-on-exec. The parent resolves only the requested fields and masks output before capture. Failed `get` substitutions emit an invalid reference so external launch fails closed. Never export a passphrase or master key.

On macOS and Linux, recheck for a live owner at the next explicit local input. Only `Vault::frontend` discovers the owner; `Vault::open` stays process-local. Bind each connection to the same user, executable and canonical database. Recheck enabled/expiry at resolution and close the endpoint on lock. Track actual Vault errors per Brush script instead of parsing stderr or relying on the final command's exit status. An `exists` miss remains a normal condition.

## Verification

On macOS, `../dev-support/deepseek-code/vault-20261215/verify_vault_refs.py agent` created a multi-field fixture, unlocked it via `/vault` in another interactive process and used a loopback model under the default sandbox. Direct and substituted references produced two correctly authenticated curl requests. Missing fields in both forms produced zero requests. The fixture values were absent from captured terminal output, model requests and inspected files. See H4a in `docs/cli-regression-tests.md`.

`python ../dev-support/deepseek-code/vault-20261215/verify_vault_shared.py` used three independent macOS tmux terminals. A pre-existing CLI and a new CLI used the owner, a foreign executable and standalone status could not, and lock or owner exit revoked access. The mock dsb received the fixture value; the terminal showed only the description, script and reference. A locked lookup followed by `true` returned exit code 1. Check the real idle editor row before sending Enter in tmux.
