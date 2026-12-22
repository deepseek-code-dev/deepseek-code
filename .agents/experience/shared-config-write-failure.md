---
name: shared-config-write-failure
description: Exercise /provider and /model refresh rollback after consolidating the model list and startup default into config.json.
---

## Symptom

The fetched-model retry test entered the saved list instead of showing an error after simulating a failed preference write.

## Cause

The provider list and default model now commit together. A failure injected into the old separate preference writer never reaches that commit. Making the config unreadable would instead exercise loading, before the edit.

## Fix

In an isolated test directory, save the initial config, then use `config::block_config_writes` to put a directory at the shared lock path. Reads still work, but `try_update_config` cannot acquire the lock. Check the original file and session selection, remove the blocking directory and retry. Test a failed atomic rename separately in the runtime.

## Verification

`provider_panel::tests::fetched_models_uncheck_all_cancel_retry_and_remove_without_adding_cursor`, `interactive_config::tests::a_failed_default_save_restores_the_list_and_selection` and `config::tests::failed_config_rename_cleans_up_the_private_temporary_file` passed on Linux.
