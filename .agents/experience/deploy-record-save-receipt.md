---
name: deploy-record-save-receipt
description: A successful managed deployment note still earns a missing-record reminder, while reading its path can suppress one.
---

## Symptom

The model gets a request to record a deployment after saving the deployment entry. A shell command that only mentions the directory can have the opposite effect.

## Cause

Managed memory tools finish during dispatch, before the ordinary builtin observer runs. Matching serialized paths cannot tell a read from a successful save.

## Fix

Observe successful save receipts at the managed dispatch site. Check the scope resolved by the store and the saved entry, not the command text. Keep later service changes pending independently.

## Verification

`memory_files::gpt_deployment_record_acknowledges_only_a_successful_managed_save` checks the file and the exact number of model requests. `model_tips::reminders_follow_the_model_set_and_unrecorded_deployments` checks a missing note. Core `deploy_record` and `deploy_memory_` cover reads, unsuccessful saves, different scopes and subsequent changes.
