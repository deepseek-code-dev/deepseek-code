---
name: deployment-memory-on-demand
description: Share deployment notes between projects without sending service inventories in unrelated model requests.
---

## Symptom
Project memory is not visible from other workspaces. Putting deployments in global memory exposes their index rows in ordinary requests, while a new directory named only in the prompt is not an authorized memory scope.

## Cause
The resident scope list drives index snapshots and change reminders as well as storage. A deployment lookup needs explicit file access but no automatic snapshot. The default indexed patch handler also accepts deletions only.

## Fix
Keep deploy in the session tool directory list only. Send the host-selected index path with the first task and let the model read the index and matching files separately. Check the switch at classification and execution, and pass single-entry additions and updates through the versioned store, which maintains the index.

## Verification
`memory_files::gpt_deployment_memory_is_shared_across_projects_only_on_explicit_read` uses two workspaces and a local endpoint to check create, update, explicit retrieval, prompt omission and preservation after disabling. Core `services::memory_files::tests::deploy_memory_` covers read-only access, stale updates, unsupported patches and index protection.
