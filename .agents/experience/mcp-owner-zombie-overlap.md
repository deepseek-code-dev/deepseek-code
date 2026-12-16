---
name: mcp-owner-zombie-overlap
description: Linux worker_sessions reports duplicate MCP child after a refused drain when the old PID is a zombie owned by an outer test host.
---

## Symptom

`session_worker::reload::tty::refused_drain_survives_exit_and_same_session_resume` reports `duplicate MCP child` even when run alone under another dcl worker.

## Cause

The stdio witness probes the previous PID with `process.kill(pid, 0)`. On Linux the probe also succeeds for an exited child whose status has not yet been collected. The abandoned child can belong to an outer subreaper rather than PID 1. A positive PID probe by itself does not distinguish a live duplicate from a zombie.

## Fix

The independent `mcp-owner-stdio.cjs` witness reads `/proc/<pid>/status` on Linux at the next launch. Only a confirmed `Z` state is excluded among visible processes; stopped processes can resume. If the entry disappeared or procfs is absent, keep the original signal-zero probe. The worker and its ownership assertions are unchanged. No special child reaper is needed.

## Verification

`../dev-support/deepseek-code/add-node-tool/observe-mcp-resume.py <worker_sessions-test-binary>` originally showed the same first PID and birth time, state `Z`, at the second launch. After the fix, `cargo test --locked --no-fail-fast -p deepseek-code-cli --test worker_sessions -- --test-threads=4 session_worker::reload::tty::` passed all 25 tests without a wrapper, including the real resume case and `mcp_owner_witness_distinguishes_live_zombie_and_reaped_pids`, which uses `waitid(WNOWAIT)` to hold the zombie until the probe finishes.
