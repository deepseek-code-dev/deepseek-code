---
name: deep-reasoning-confirmation-host
description: A Deep turn tells the model to ask for destructive-operation confirmation in bypass mode or with no answering host.
---

## Symptom

Even `dcl --yolo --print` sent a Deep reasoning instruction requiring user confirmation before a destructive operation.

## Cause

The model loops appended the same instruction for every Deep turn without checking the permission manager or the host capability used by `AskUserQuestion`. Print mode alone cannot distinguish an unattended run from an SDK host that can answer.

## Fix

Snapshot the execution policy at turn entry, before protocol continuations. Only Deep turns in `ask`, `accept-edits`, and `plan` with an answering host add the destructive-operation confirmation requirement. Select autonomy for `auto` and bypass independently of reasoning; `dontAsk` is not bypass. Render one `# Execution Policy` after session rules and the non-interactive notice on the request copy, never in the editable prefix or history. Tool approval policy is independent.

## Verification

Core `deep_confirmation_rule` and `execution_policy_follows` tests cover all six modes, three reasoning levels, both host states, customization, mode changes and cached prefixes. CLI `sdk::deep_confirmation_rule_reaches_print_and_sdk_hosts` checks loopback Chat requests for ordinary, yolo and auto runs. `codex_websocket::stable_prefix` and `compaction_cache_prefix` verify that complete main requests retain one policy across tools and resume, while compaction requests omit it.
