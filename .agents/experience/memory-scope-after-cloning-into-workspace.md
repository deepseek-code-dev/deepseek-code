---
name: Memory scope changes after cloning into the current workspace
description: Diagnose a worker's “Memory scope changed” error when the same directory becomes a Git repository mid-session.
---

## Symptom
A worker fails with `Memory scope changed; explicitly rebind the session before using memory` after a clone into the session's working folder. The outer session-write error has no SQLite extended code.

## Cause
The old session saved a memory key for an ordinary directory. Once `.git` existed, the derived key used the Git common directory instead. The session rejected that key even though the project itself had not changed.

## Fix
Use the locally trusted project ID as the memory directory name, not a path or Git hash. `db/project_repo/identity.rs` verifies the primary folder and its marker before use. Adding or changing Git metadata does not select another memory directory in the current session, a delegated child, or a new session. Session-only extra paths do not change that ID. Old path-based keys are not migrated.

## Verification
Linux core tests `file_memory_git_metadata_cannot_redirect_project_memory`, `file_memory_project_id_survives_trusted_folder_changes` and `git_metadata_changes_preserve_delegated_project_memory` passed. CLI `memory_files::git_init_keeps_project_memory_on_resume_and_in_new_sessions` passed against a local mock. `rename_keeps_identity_and_session_subdirectory_but_copy_is_separate` checks rename vs. copy and `independent_data_roots_adopt_the_same_complete_marker` checks concurrent first use.
