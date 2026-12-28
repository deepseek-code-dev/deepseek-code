---
name: tmux-session-send-arguments
description: tmux_sessions.py send exits 2 when --dcl separates the target session and message.
---

## Symptom

`send ID --dcl dcl -- text` fails before any queue operation. Retrying the same text with the options first works.

## Cause

Python argparse can mark the optional positional text absent after reading the session. When an option follows, the text and its `--` delimiter remain unparsed. An unfiltered argument error can repeat private message text.

## Fix

In the send subcommand, handle only a single leftover literal or a delimiter followed by one literal. Reject unknown flags, multiple bodies and simultaneous `--file` and text without printing the body. Do not replay a submission whose delivery is uncertain.

## Verification

`python3 -B crates/runtime/src/skills/bundled/skills/dc-docs/scripts/test_tmux_sessions.py -v` passed 14 offline tests, including interleaved flags, option-like text, one queue invocation and failure redaction. On Linux, `python3 -B ../dev-support/deepseek-code/session-a40e036c/session_control_smoke.py target/debug/dcl` also delivered `send ID --dcl PATH -- text` to an idle CLI on an isolated tmux server using a loopback model.
