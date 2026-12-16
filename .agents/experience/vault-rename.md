---
name: vault-rename
description: Vault editing skips Name, or correcting a credential name loses the values of fields left blank.
---

## Symptom

In `/vault` and `dcl vault update`, the first selectable field was Description. Merely making Name editable would leave the save path looking for the original values under the new name.

## Cause

The edit flag excluded index zero from navigation and input. The encrypted record lookup used the current form name as both the lookup key and the destination.

## Fix

Track the original credential name separately. Start editing on Name. In the immediate write transaction, reject a missing source or occupied destination, merge blank values by field name from the source, then seal the replacement using the same record ID. Do not delete and recreate the credential.

## Verification

The CLI test `edit_can_correct_a_credential_name_without_retyping_values` reproduced the old focus at index 1 instead of 0. The H4a Vault, core and CLI tests in `docs/cli-regression-tests.md` passed after the change. On macOS, `verify_vault_cursor.py` and `verify_vault_narrow.py` under `../dev-support/deepseek-code/vault-20261215/` exercised collision, cancellation, save, unlock and a fresh process resolving the new reference against temporary data.
