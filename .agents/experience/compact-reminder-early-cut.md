---
name: compact-reminder-early-cut
description: Distinguish an early CompactContext call from an automatic or idle cut on a 258k window.
---

## Symptom

An active task used 157,376 of 258,000 input tokens and immediately requested a summary, although automatic compaction was set to 80%. The next main request no longer reused the old cached prefix.

## Cause

The previous default reminder instructed the model to call `CompactContext` immediately at 60%. The host estimated 158,965 tokens including recent growth. This was a model tool call, not the engine crossing its automatic threshold. Idle compaction checks estimated active history and cache expiry while waiting for input, not mid-turn provider usage.

## Fix

For ordinary windows, send one advisory at 70% per turn prefix, reset it on a successful cut, and request immediate compaction at 75%. Leave automatic compaction at 80%. A manual reminder setting replaces both tiers. Windows of at least 1M keep 40% immediate and 45% automatic. The separate idle minimum is 65% clamped to 64,000–200,000 tokens.

## Verification

`context_usage_reminder_is_advisory_once_then_requests_compaction` reproduced the early instruction before the change and passed afterward, including the 180,600 and 193,500 boundaries and reset. `mid_turn_auto_compact::compact_context_repeats_at_the_live_tail_until_requested_or_automatic_cut` checks the live tail, unchanged prefix and single cut on Chat, Messages and Responses. `idle_compaction::tests::dynamic_min_tokens_scales_with_context_window_and_clamps` checks 167,700 at 258k and 200,000 at 1M with the environment override unset.
