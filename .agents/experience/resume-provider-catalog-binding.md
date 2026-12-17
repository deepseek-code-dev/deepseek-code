---
name: resume-provider-catalog-binding
description: Cold resume and Restart after unrelated catalog edits; distinguish an unverifiable V2 snapshot from V3 account or route changes.
---

## Symptom

History restores, but the next prompt or automatic continuation reports `Session credentials are unavailable; explicitly select a provider before submitting`. The previous request succeeded and the rejected continuation has no new request record.

## Cause

The V2 fingerprint covers the entire catalog and captured environment. Adding models to another provider changed that fingerprint. Without a worker holding the original snapshot, `worker_binding::restore_observed` could not distinguish this from an account change. The Restart tool also used to skip the live snapshot transfer performed by `/restart`.

## Fix

Keep exact fingerprints for publication. `native_engine/session_binding/recovery.rs` records V3 digests alongside model options. On cold recovery verify the selected route, resolved model, account and relevant adapter inputs before installing only the previously authorized entries. IPC must validate the supplied snapshot itself, not just its selected model. Both restart paths use `restart::prepare` and preflight automatic continuation against the carried generation.

Older bindings gain proofs only from a verified complete snapshot. If the legacy digest already differs and no live worker holds it, confirm the account and endpoint, then explicitly select `dcl --resume <id> --model 'provider::model'` once. Do not edit the database or bypass verification.

## Verification

`cold_resume_survives_unrelated_catalog_changes_without_authorizing_new_accounts` reproduced the failure before the change and passed afterwards. With two isolated loopback providers, adding two models to the second left plain resume on generation 1 with one request to the original model. Changing the selected key, URL or protocol produced zero HTTP requests. An old executable could reopen a verified, upgraded V2 session at generation 1. An already mismatched V2 session remained blocked until explicit reselection, then resumed at generation 2.

On macOS PTYs, `/restart --continue` and `ToolLoad` followed by `Restart(auto_continue: true)` each continued once, including launch-only endpoints. Plain restarts waited for input. A replacement with a stale generation or changed key showed a pause notice and made no additional requests.

Do not use a successful warm Restart or `--version` alone as evidence of the fix. Two installed 3.1.0 builds both continued with a live Worker. To distinguish them, seed a fresh session with `--print` and let it exit, add two models to the other provider, then launch `--resume <id> --binding-generation 1 --restart-continue` in a PTY. The old build printed the continuation banner followed by the credentials error with no new request. The fixed build continued exactly once with the original history, account and generation.
