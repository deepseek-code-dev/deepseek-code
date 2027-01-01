---
name: Count voiced frames rather than elapsed time for phone interruption
description: A click, short acknowledgment or delayed packet echo cuts off a telephone answer and empty recognition leaves no reply.
---

## Symptom

A brief VAD onset could discard the current answer even when Qwen produced no words. Starting a 250 ms timer at onset still counts the silence after a click as speech.

## Cause

The phone endpoint stays active for 416 ms of quiet. `speaking` includes this tail; it is not evidence of continued voice. Once a reply is dropped its queued audio and model stream cannot be resumed.

## Fix

Count only voiced 32 ms Silero frames. Separate `Start` from `Sustained` and invalidate any speculative decode on resumed voice, including the frame reaching the threshold. Reject a correlated quiet copy of recent playout before VAD. If a sustained interruption has no words, answer the last real question again, without adding a synthetic caller message or committing an unfinished clause.

## Verification

`cargo test --locked -p deepseek-code-phone --lib --test loopback -- empty_interruption inbound_routes delayed_quiet` passed. A synthetic PCMU caller mixing delayed -25 dB playout, noise, a cough-like burst and a short acknowledgment into the real voice pipeline produced no interruptions or extra model turns.
