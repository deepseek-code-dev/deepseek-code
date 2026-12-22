---
name: unstaged-runtime-inventory
description: Verify the tracked-file SQL inventory during an unstaged crate move without changing the user's Git index or accepting unrelated baseline drift.
---

## Symptom
The runtime directory exists and compiles, but an unstaged rename leaves `git ls-files` reporting the old paths. The SQL inventory can report obsolete allowances even after the TSV paths have been updated.

## Cause
`session_db_inventory` selects paths from the Git index and reads bytes from disk, skipping missing paths. `session_resolver_inventory` instead walks the source directories. A filesystem rename alone does not make the two scans inspect the same files.

## Fix
For verification before staging, use a private `GIT_INDEX_FILE` under the project's scratch directory. Map only the moved path prefix in `git ls-files --stage -z` records, import them with `git update-index -z --index-info` into that index, and include the task's new source files there. Verify the inventory path counts. Do not refresh the fingerprints or change the real index to suppress failures.

## Verification
Run the runtime `session_db_inventory::` and `session_resolver_inventory::` tests with the private index. For comparison, compile the original standalone test modules with `rustc --test` against the same dependencies, setting `CARGO_MANIFEST_DIR` to the original crate in a clean `git archive HEAD` tree. Run with the archive as `GIT_WORK_TREE` and a separate index populated by `git read-tree HEAD`. At `db790a7e`, normalizing only the moved prefix produced identical SQL violations and identical actual and expected resolver rows. Both guards still failed on that baseline.
