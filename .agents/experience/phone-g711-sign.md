---
name: Check both G.711 sign conventions across the full PCM range
description: Use when A-law call playback is inverted even though μ-law and silent frames look correct.
---

## Symptom

An A-law encode/decode round trip changed the sign of PCM samples. The silence byte alone did not reveal the problem.

## Cause

After removing the wire masks (0x55 for A-law and 0xff for μ-law), the high bit denotes positive for A-law but negative for μ-law.

## Fix

Interpret the sign according to the negotiated law, using a wider integer for the absolute value of the most negative input.

## Verification

`cargo test --locked -p deepseek-code-phone --lib g711_and_jitter_wrap` checks all 65,536 signed inputs for each law, the silence bytes, reordering and timestamp wrap. A separate loopback peer decoded outgoing PCMA with an independent codec and Qwen recovered the English disclosure and three replies.
