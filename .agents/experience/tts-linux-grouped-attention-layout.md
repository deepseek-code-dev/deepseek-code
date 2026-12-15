---
name: tts-linux-grouped-attention-layout
description: A successful one-sentence warmup can hide a Candle non-contiguous rhs failure when Qwen3-TTS pairs query heads across a multi-passage batch.
---

## Symptom
On Linux x86-64, a single short sentence returned a valid WAV, but an eight-passage request returned HTTP 503 at the first single-token predictor step. Candle reported `MatMulUnexpectedStriding` for values with shape `[8, 8, 3, 128]` and strides `[128, 1024, 8192, 1]`. Tests using randomly generated contiguous KV tensors passed.

## Cause
With grouped queries each pair of query heads uses one KV head. Removing the repeated heads also removed a materialization that hid the time-major layout from `KVCache::update`. Candle 0.11 CPU matmul needs a uniform step across batch and head dimensions. Batch one is a special case, so the warmup did not reveal the error.

## Fix
Reshape the single-token queries to `[batch, 8, 2, 128]`, make the transposed keys and the values contiguous, then restore the 16 query heads. Keep the key copy even when the strided multiplication is accepted: the alternative kernel changes F32 reduction order for short histories. Do not share KV state between passages.

## Verification
Construct the values in `[length, 8, batch, 128]` order and transpose axes 0 and 2, as in `linux::predictor::tests::paired_queries_match_repeated_kv_heads`. The eight-way length-three case reproduced the original error without the value copy. A separate probe with 19 shapes matched the repeated-head reference bit for bit with both contiguous conversions. At batch eight and length 16, one attention calculation averaged 215 µs instead of 430 µs over 40 iterations on a Ryzen 7 8745H. This is not an end-to-end timing.
