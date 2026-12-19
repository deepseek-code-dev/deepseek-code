---
name: max-turns-wakeup-run-budget
description: Notification wake-up turns are not new user runs; reset the per-run `--max-requests` request counter in `Session::turn`, not in turn finalization, or `-p`/SDK spend an extra request after the budget.
metadata:
  type: project
---

## Symptom

`dcl -p --max-requests 2` whose first turn used `Bash(run_in_background)` and a text response still called the model again when the managed shell finished. `background_commands::run_limit_reached` returned false because it only recognized a `/goal` paused with "Maximum turns reached", and ordinary `-p`/SDK runs have no goal. SDK runs had the same gap.

## Cause

There was no per-run request count outside a goal. The existing goal budget uses `goal.model_requests - goal.run_start_requests`, reset by `session_goals::begin_input` only for real user input. Notification turns run through `dispatch_input`/`execute_queued`, not `Session::turn`, so a reset placed in turn finalization would also zero the budget for the wake-up turn itself.

## Fix

- `Session` keeps `run_model_requests: AtomicU64`.
- `Session::turn` resets it before a user-submitted prompt; `dispatch_input` does not.
- At the end of `run_timed_turn`, add `GoalRequests::usage().1` to the counter (the same collector that feeds goal usage), so every attempt's primary requests count once.
- `run_limit_reached` returns true when the counter reaches the limit or the goal is paused for "Maximum turns reached".
- `TurnRequest.max_requests` uses `limit - spent` (`turn_goal` delta when a goal is active, the run counter otherwise) with `.max(1)`, so a notification turn cannot exceed the run budget.

## Verification

- `cargo test --locked -p deepseek-code-cli --test worker_sessions background_wakeup:: -- --test-threads=1`: 5 passed. `max_requests_stops_without_spending_a_notification_request` makes the shell finish before the 2-request turn ends and still observes exactly 2 model requests and one stream-json `result`.
- `cargo test --locked -p deepseek-code-cli --test sessions_misc sdk:: -- --test-threads=1`: 102 passed, 6 pre-existing baseline failures; `sdk::max_turns_executes_tool_then_fails_once_without_another_model_request` is not among them, so a single turn that hits `max_turns` still executes its tool and fails without another request.

Since 2026-12-19 `--max-requests` is the request limit described here. `--max-turns` counts whole turns, and `Session::run_limit` checks both.
