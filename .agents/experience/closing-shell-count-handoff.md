---
name: closing-shell-count-handoff
description: After Ctrl+B the idle status bar shows one shell but the completed turn sometimes omits “1 shell still running”.
---

## Symptom
The compact Node PTY test times out at “waiting for background receipt”. The task has moved to the background and the idle footer shows it, but the completion line only reports the duration and time.

## Cause
The live loop stored the closing count in the same field as the periodic footer count. A tick between receiving `Update::Shells` and `Update::Stop` could replace a fresh handoff count with the previous poll's value.

## Fix
Keep the explicit handoff snapshot separate until `Stop`. Use the polled shell count only if the caller did not provide a closing count. An explicit zero is valid.

## Verification
`cargo test --locked -p deepseek-code-cli --test terminal_pty background_panel::node::node_ui_compact_live_call_moves_to_background_and_keeps_logs -- --exact --nocapture` on Linux showed both the completion suffix and the matching idle count. The same test stopped the task and checked its output after resume.
