---
name: Restore the inline transcript after an idle panel
description: A cancelled /tasks visit leaves prompt borders or blank rows above the completion line.
---

## Symptom

Closing an idle panel leaves a bordered command in the conversation, scrolls the answer away on repeated visits, or exposes stale rows until something repaints the terminal.

## Cause

The submit handoff records a prompt for the next turn. Releasing that handoff clears the composer, not the recorded prompt. A relative picker can also scroll the primary buffer when it grows from the bottom. Erasing the picker does not reconstruct the rows it displaced.

## Fix

Treat standalone panel commands as borrowing the viewport. Keep the command and original transcript end with the retained scrollback. Give relative pickers a temporary alternate screen. Repaint the primary viewport, including the pinned first row, before the next idle notifications; record the deferred command only if it prints output. Do not use the idle handoff for the running turn's embedded task view.

## Verification

Run `cargo test --locked -p deepseek-code-cli --test terminal_pty background_panel::restore:: -- --test-threads=1`. Keep a single vt100 parser, reply to cursor queries from its actual cursor and compare every row after one and ten visits. A transcript suffix or a fixed cursor reply cannot establish restoration. Windows compositor repaint still requires the ConPTY steps in `docs/cli-regression-tests.md`.
