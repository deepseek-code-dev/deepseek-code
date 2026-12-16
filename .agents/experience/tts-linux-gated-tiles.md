---
name: tts-linux-gated-tiles
description: Keep Qwen3-TTS feed-forward activations in the down projection's tile layout when eight to ten Linux x86-64 passages decode together, but not during prefill.
---

## Symptom
On the Ryzen 7 8745H, the ten-passage predictor still spent about 45 ms of a 141 ms frame in the gate and up projections and activation after parallelizing the independent projections. Applying the same tiled optimization to all batch sizes slowed the four-passage predictor in a separate comparison.

## Cause
The two projections packed the same input twice, then unpacked both results into passage-major tensors. SiLU, multiplication and packing for the down projection required additional passes. The tradeoff between reducing these copies and parallelizing the two projections separately depends on the active batch size. A sequence length of one is not sufficient to identify decode: the first text token after a shared voice prefix still uses the prefill reduction order.

## Fix
Pass the phase explicitly. For eight to ten passages in the decode phase, pack once, compute 64 rows of gate and up per worker task and write the F32 SiLU product straight into the down projection's packed input. Reuse the existing projection kernels and honor nonzero tensor offsets. Leave prefill and smaller batches on their previous paths.

## Verification
`cargo test --locked --release -p deepseek-code-tts --lib gated_tiles_match_separate_projections_and_silu` compares the final output bits for 8, 9 and 10 passages, including narrowed inputs and weights. Against `5bb967e2`, alternating warmed builds on 16 Rayon threads gave 28.3044 → 27.5880 s and 28.4266 → 27.6024 s for the forecast with seeds 42 and 17. All 3,168,000 F32 samples matched. Check the [nine- and ten-way instruction sequences](tts-linux-projection-register-spills.md) in the actual Release build as well. These are Linux CPU timings, not M2 results.
