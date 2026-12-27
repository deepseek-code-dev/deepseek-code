---
name: A project moved inside a new directory at its old path
description: Diagnose dcl's “Project directory was replaced” when the original checkout is now a child of a newly created parent.
---

## Symptom

Creating a CLI session fails with “Project directory was replaced” even though the path is trusted. Opening the nested checkout can instead report that the project is already registered at another path.

## Cause

The saved workspace path names a different directory. On Linux, `verify_primary` compares the device and inode before reading the marker. `moved_primary` only reconnects a matching checkout automatically when the old path no longer exists. Full access does not change these checks.

## Fix

Start an interactive `dcl` in the replacement parent. When a direct child matches both the original fingerprint and the marker's project ID, the default is to exit. The new-project option reconnects the original and registers the parent separately. The path-only option opens the verified child with the original sessions and memory and does not register the parent. For a move elsewhere or a CLI without the path-only option, launch in the original checkout's new directory and confirm reconnection there. If the original cannot be verified, review the primary folder in Desktop project settings instead. `sessions trust` does not relocate a project. Do not copy a marker or clear the database.

Keep the prompt outside database transactions. The confirmed target must determine the launch directory before session creation: publication checks that directory against the selected project. `WorkspaceRecovery` still rechecks both directories and the stored binding inside the create-intent transaction before calling `relocate`. Only the new-project option claims a separate marker on the parent. Change the CLI working directory only after resolving the published original session.

## Verification

Compare `stat -Lc '%n %d:%i'` on both directories with `workspace_path`, `root_identity` and `id` in `deepseek_code_projects` in `global.db`. Only the child matched both the saved fingerprint and `.agents/deepseek-code.local.json`; the parent matched only the path.

In a Linux PTY with an isolated data directory and mock provider, create a session with the old CLI, then move `repo` into a new `repo/repo`. Both old and new non-interactive launches refused the replacement. After explicit confirmation in the new interactive CLI, `/project` showed a new ID at the parent. `--resume` opened the original session in the child with its original ID. Both database paths and fingerprints matched the directories on disk.

`db::project_repo::identity::tests::reused_` covers a registered ancestor, an occupied old path after a rename, copied markers, symlinks, a swap during confirmation, retry after rollback and resuming a prior session in the relocated subdirectory. The `background_panel::project::reused_path_` Linux PTY tests exercise both targets, default refusal, Esc and spacing under `--yolo`. In an isolated upgrade from a0da9157, choosing the path-only option kept the same `/project` ID, opened `repo/repo` and left `repo` without a marker.
