---
name: idle-compaction-pty-raw-input
description: The idle-compaction PTY test times out on the second draft after Ctrl+C, with the draft echoed over the banner on macOS.
---

## Symptom

`idle_compaction_succeeds_after_ctrl_c_advances_foreground_scope` failed before the second turn. The prompt was empty and `hello` appeared over the first line of the screen. Bracketed paste echoed the escape sequences there too.

## Cause

The interrupted turn can draw the prompt before the editor has re-enabled raw input. Waiting for the interruption notice and an empty prompt alone still allowed the Unix terminal to echo the draft in canonical mode.

## Fix

After the interruption notice and empty prompt, pump terminal output until the PTY's `ICANON` flag clears, with a deadline. Send the ordinary draft and verify it on the editor row before sending Enter.

## Verification

On macOS, `cargo test --locked -p deepseek-code-cli --test worker_sessions idle_compaction_succeeds_after_ctrl_c_advances_foreground_scope -- --test-threads=1` reached the second reply, received the idle summary and observed exactly one summary request.
