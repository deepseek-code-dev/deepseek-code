---
name: Count audible speech inside VAD frames for phone interruption
description: A click, short acknowledgment or delayed packet echo cuts off a telephone answer and empty recognition leaves no reply.
---

## Symptom

A brief VAD onset could discard the current answer even when Qwen produced no words. Starting a 250 ms timer at onset still counts the silence after a click as speech.

## Cause

The phone endpoint stays active for 416 ms of quiet. `speaking` includes this tail; it is not evidence of continued voice. Even eight positive 32 ms frames do not guarantee 256 ms of speech. A 240 ms acknowledgment can overlap nine frames depending on its alignment with 20 ms RTP packets, and Silero can stay positive into silence. Once a reply is dropped its queued audio and model stream cannot be resumed.

## Fix

Count only 8 ms blocks above the energy floor inside positive Silero frames. Reset a partial count after 96 ms of quiet and emit `Sustained` once at 256 ms. Separate it from `Start` and invalidate any speculative decode on resumed voice, including the frame reaching the threshold. Reject a correlated quiet copy of recent playout before VAD. If a sustained interruption has no words, answer the last real question again, without adding a synthetic caller message or committing an unfinished clause.

## Verification

`cargo test --locked -p deepseek-code-asr --lib tiny::phone::tests` and `cargo test --locked -p deepseek-code-phone --lib --test loopback -- empty_interruption inbound_routes delayed_quiet` passed. Across all eight RTP-to-VAD offsets with real Silero, a 240 ms synthetic acknowledgment triggered 2/8 times before the finer counter and 0/8 after; a full question triggered 8/8. The mock SIP call with delayed -25 dB playout, noise, a cough-like burst and that acknowledgment completed without extra model turns.
