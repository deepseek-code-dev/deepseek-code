---
name: compact-reminder-terminal-probe
description: A dcl --print test reaches automatic compaction without the CompactContext reminders seen in the terminal.
---

## Symptom

A fresh `dcl --print --no-interactive` process using a streaming mock crossed the 70% and 75% thresholds without any reminder, but still summarized and continued at 80%.

## Cause

`Session::prepare_request_host` in `crates/cli/src/session.rs` seeds context usage only for a locally owned terminal turn, including a live terminal's worker. Without that snapshot `compaction_requests_available` returns false. Automatic compaction uses its own usage tracking.

## Fix

Exercise interactive reminder behavior in a PTY with `dcl repl`. Check that `CompactContext` is advertised and match numeric reminders only in newly appended messages. Do not count earlier reminders retained in the cached prefix.

## Verification

The installed macOS release, with the same loopback Chat fixture under a PTY, showed one 70% advisory and a 75% immediate reminder for 258k, and a 40% immediate reminder for 1M. Ignoring those requests led to automatic cuts at 80% and 45% respectively. Calling the tool at 75% instead also yielded one saved boundary and a continuation. Probe: `../dev-support/deepseek-code/compaction-20261215/dcl_compaction_install_probe.py 258000 1000000 258000+` with Python 3.
