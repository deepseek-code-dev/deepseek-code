---
name: tts-linux-predictor-fixed-history
description: Avoid repeated CPU KV concatenation on the Qwen3-TTS predictor's 14 single-position steps without changing floating-point reductions or passage boundaries.
---

## Symptom
After waveform weight packing, the code predictor still took 12.82 s of a 25.68 s warmed ten-passage forecast on the Ryzen 7 8745H. Reusing the three projection inputs alone had not provided a repeatable benefit.

## Cause
The CPU predictor's concat cache grows keys and values on all five layers at every new code position. Each audio frame starts fresh with two prefill positions and always has exactly 14 one-position steps. This short, uniform history is specific to the predictor. Talker passages have independent lengths and offsets.

## Fix
After the existing prefill probe passes, on AVX-512F and 8–10 passages, seed a private fixed cache per frame from each layer's actual prefill strides. Use `[128,16]` keys to vectorize across time, `[16,128]` values to preserve chronological FMA order, and only the live prefix for softmax. Reuse BF16 projections on F32 slices. Obtain the rotation coefficients from the model by rotating `(1,0)` instead of reconstructing the frequencies. Keep the original masked prefill and final embedding reduction. Fall back to the tensor loop for other widths, unsupported configurations or failed cache reservation.

## Verification
Against the same waveform build, two warmed rounds in opposite orders with seeds 42 and 17 on 16 Rayon threads reduced mean predictor time from 12.816 to 12.265 s and mean synthesis from 25.681 to 25.279 s. All 6,336,000 paired F32 samples matched. Check each layer output too: comparing only the winning acoustic codes can miss rounding changes. Single-sentence warmup does not exercise this kernel.

`transposed_keys_preserve_each_attention_prefix` verifies histories 3–16 with offsets and poisoned future entries. `TTS_TEST_MODEL=/path/to/Qwen3-TTS-12Hz-0.6B-CustomVoice RAYON_NUM_THREADS=16 cargo test --locked --release -p deepseek-code-tts --lib predictor_layers_codes_and_embedding_bits -- --ignored` passed for all 70 layer outputs at ten passages and codes plus embedding sums at 10/8/9/10 passages. When starting the layer comparison from position 1 of a two-token prefill, materialize the strided view with `contiguous()` before the reference RMSNorm. Normal synthesis instead reads a fresh embedding for the previous code.
