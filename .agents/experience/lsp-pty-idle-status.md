---
name: lsp-pty-idle-status
description: The Linux PTY fixture issues /lsp status during streaming or misses the worker PID at the bottom of the listing.
---

## Symptom

The compact LSP test sees the model's final text and a prompt, but `/lsp status` is refused as a mid-turn command. After waiting for completion the test can still miss the process row, even with the worker heading visible.

## Cause

The queue editor can already be visible when the last text delta arrives. It does not mean the idle command dispatcher is ready. The basic Linux PTY helper also answers cursor queries with a fixed row, which can put the next editor over the end of a long command result.

## Fix

Wait for the completed-turn line on the fresh run and submit the visible idle draft. Check the PID and state in the PTY output starting at command submission, not older transcript rows. Verify the settled screen separately with a terminal that reports the real cursor position.

## Verification

`cargo test --locked -p deepseek-code-cli --test terminal_pty background_panel::lsp::lsp_definition_title_and_result_survive_resume -- --exact` passed on Linux. In a private 120×40 tmux session a ToolScript document-symbol query against rust-analyzer followed by `/lsp status` showed the worker PID, readiness, RSS and idle time above the prompt. The client exited normally.
