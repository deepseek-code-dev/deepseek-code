---
name: ToolScript deployment memory owner
description: A deployment entry is available to direct Read but a nested Read or ApplyPatch gets a workspace denial.
---

## Symptom
QuickJS fs refuses deployment entries outside the workspace. With only the outer ToolScript approved, the private worker can also refuse a managed patch as an ordinary file operation.

## Cause
The worker lacks the owner's FileMemory, and the approval host originally did not inherit it. The worker's ordinary file permission check cannot classify a managed target.

## Fix
Keep fs sandboxed. Route deployment Read and single-entry ApplyPatch to the session host, which verifies a managed target before running the normal tool and permission pipeline. Keep both calls on the same host for read stamps.

## Verification
`cargo test --locked -p deepseek-code-cli --test tools_cli toolscript_deploy_memory` uses a temporary data directory, a mock provider and the private worker. Only ToolScript is preapproved; the managed patch and read succeed and fs remains denied.
