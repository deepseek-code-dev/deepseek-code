---
name: Keep telephone history separate from the terminal turn in a shared session
description: Reusing a session for calls can expose terminal content or split the terminal's tool request and result.
---

## Symptom

A returning caller needs the previous conversation, but the same session can contain private terminal messages, tool results and compaction summaries. A new call can arrive before a terminal reply finishes.

## Cause

The normal model history mixes sources. User and assistant roles alone do not identify a phone exchange. A terminal can hold the session open while idle, and an active execution needs its tool messages to remain together.

## Fix

Stamp phone messages in the same transaction as the append. Build the phone snapshot from those marked rows and queued call entries only. Check for a running execution inside the shard write: publish directly when idle, otherwise queue durably and drain in order when the turn finishes or abandoned execution is settled. Present call content to a terminal as quoted untrusted data, not instructions.

## Verification

`cargo test --locked -p deepseek-code-cli --bin dcl -- phone::tests::phone_history_is_private_during_terminal_tools_and_after_recovery` passed. The test checks an idle lease, a live tool segment, an unchanged in-flight history, the next request's ordering, abandoned-turn recovery, exclusion of terminal canaries and bounded recent phone history.
