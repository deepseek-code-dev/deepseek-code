---
name: tts-linux-custom-voice-prefix
description: Linux Qwen3-TTS repeats almost all 28-layer CustomVoice prompt work for each passage, even after batched generation is fast.
---

## Symptom
On a Ryzen 7 8745H, starting ten short passages took about 1.84 seconds before generating the first frame. Running those starts on the same Rayon pool in parallel still took about 1.4 seconds.

## Cause
In the pinned TaleChime 0.4.1 CustomVoice path, the role, language and voice positions precede the first text token. The 28 causal layers cannot see the later text at these positions. Computing them independently reads the same weights repeatedly. The first text token itself is passage-specific and was evaluated as part of a multi-position matrix product, not a decoding step.

## Fix
For a group of nonempty passages starting together in one Linux x86-64 request, call `prefill_custom_voice` once with no text. Derive the prefix length from its output. A zero-length `AnyKVCache::update` exposes each layer's keys and values without advancing the position. Seed fresh CPU concat caches from these tensors, then append each passage's own projected first token plus `CODEC_BOS` at the original offset. Use `Projection::prefill` for the transformer but `Projection::forward` for the last-position codec head. Keep sampling, trailing text and histories separate. Use the original prefill for one passage, an empty token list, or a failed reduction-order probe. Never reuse a text-dependent cache across requests.

## Verification
Compare the full keys and values of every layer, hidden state and logits with separate calls for the same token IDs, not only the chosen first code. In a 2–10 passage prototype, both Chinese and English language settings matched bitwise. Ten Chinese prompts took 1.819 s independently versus 0.226–0.229 s together, excluding later text, sampling and audio. Run `TTS_TEST_MODEL=/path/to/Qwen3-TTS-12Hz-0.6B-CustomVoice RAYON_NUM_THREADS=16 cargo test --locked --release -p deepseek-code-tts --lib batched_predictor_matches_streaming_pcm -- --include-ignored --test-threads=1`. This also checks repeated and different first tokens, 1–11 passages of eight frames each, slot reuse, frame limits and cancellation. The ten-passage case fell from 58.76 to 38.54 ms per output frame on this short test; do not extrapolate this ratio to long recordings.
