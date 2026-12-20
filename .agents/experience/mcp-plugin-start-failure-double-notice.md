---
name: mcp-plugin-start-failure-double-notice
description: A plugin MCP start failure was announced twice because the turn path reconciles MCP again right after reload_plugins
metadata:
  type: reference
---

## Symptom

Making `plugins::sync_mcp` return a start failure as a notice instead of an error still produced the same `MCP: plugin:<id> failed to start` notice twice on the first turn, and the broken server was retried on later turns.

## Cause

`Session::run_timed_turn` calls `reconcile_mcp`, then `reload_plugins`, then `reconcile_mcp` again (`crates/cli/src/session.rs`). `sync_mcp` adds a plugin server through `add_server`, which persists a new `mcp-servers.json` revision; the following `reconcile_config` sees that config-file change, treats the new server as a start candidate, and starts it a second time. Separately, `sync_mcp` itself re-attempted an unchanged failed definition on every turn.

## Fix

`McpServerManager` records one `(id, config)` start attempt for plugin-owned servers, and `sync_mcp` retries only newly added or changed definitions. `reconcile_config` skips a plugin definition whose start was already attempted, so the second reconciliation neither restarts it nor repeats its notice.

## Verification

`cargo test --locked -p deepseek-code-cli --test session_worker reload::plugin_mcp_start_failure_is_announced_once_and_turns_continue` — 1 passed: two turns reach the mock provider and exactly one failure notice is emitted. Without the fix, turn 0 failed with the propagated `Starting plugin MCP server ...` error.
