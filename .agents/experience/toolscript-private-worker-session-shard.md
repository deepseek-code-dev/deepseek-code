---
name: toolscript-private-worker-session-shard
description: ToolScript J2 fixture fails with Task not found or no such table peripheral_settings before the first nested call.
---

## Symptom

The legacy J2a/J2b scripts fail during database preparation, before testing any permission checks. The task exists in the file created by the fixture, not in the file the worker reads.

## Cause

The old fixture assumes a single database. Workers now read a task database and a session shard, and check the exact session incarnation recorded at launch.

## Fix

Use the current `Stores::create` and put `SessionDb::address()` into `JobSpec.history`, as in `crates/cli/tests/super_agent/toolscript_super_agent.rs`. Keep provider and settings files under `config`, jobs in `tasks/toolscript-jobs`, and tasks in `data/session-tasks/<session>.sqlite3` (`deepseek_code_tasks`). Inject faults into the selected `data/sessions/<session>/session.db` in `deepseek_code_peripheral_settings`: `cli.permissions` has no session suffix; `cli.permission-mode.<session>` keeps it. Do not change production storage or relax incarnation checks for a historical fixture.

## Verification

With only the fixture layout and address adapted, the real private CLI worker passed five initialization and five live refresh scenarios. Invalid permissions, mode or hooks failed before the first call; corruption during execution preserved the completed first call, blocked the second marker and prevented terminal replay. Changing Allow to Deny was observed by the next admitted call after refresh.
