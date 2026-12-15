---
name: tts-linux-batched-projections
description: Linux x86-64 Qwen3-TTS passages can share a BF16 projection scan without sharing attention state or changing F32 reduction order.
---

## Symptom
Four CPU workers sharing F32 tensors still needed 227.86 s for 71.28 s of speech on a Ryzen 7 8745H. Increasing the worker count helped little. The first projection comparison, using only 37 output rows, also differed from Candle in the last bits.

## Cause
Sharing tensor storage does not combine the four matrix-vector products. Each frame uses a 28-layer talker and a 5-layer predictor with one prefill and 14 single-token steps. The predictor starts over every frame, while talker histories can have different lengths. The `gemm` 0.19 AVX2 single-vector path uses eight 8-lane accumulators and a specific reduction order. Tiny test matrices with 256 or fewer outputs dispatch to a different kernel. Even with shared scans, every step still reads the weights if only one passage is active. Counting characters before expanding units underestimated how long the densest part of the forecast would take.

The two-position predictor prefill still took over three seconds per forecast. Flattening the positions into separate single-token calls changes rounding: the reference uses matrix multiplication with a cache-dependent reduction depth, not the single-vector reduction above. The positions also need causal masking.

## Fix
For the pinned 0.6B checkpoint on AVX2/FMA Linux CPUs, read the original BF16 rows once for up to ten inputs, expand each weight to F32 and match the F32 fused multiply-add and reduction order. Limit the batch to the Rayon thread count. Four is still the cap for independent streaming workers, not for projections sharing a scan. Batch only within one request. Rebuild the predictor cache per frame, keep talker attention and sampling state per passage, and restore the original order after refilling slots. Keep the streaming fallback. Do not enable these kernels in the Apple build.

For the predictor's two positions and the first text positions after the [shared voice prefix](tts-linux-custom-voice-prefix.md), sum 512 consecutive F32 products per block, vectorizing across positions and reusing input for four output rows. Keep the predictor's original masked attention calculation. At load, compare the five-layer output of a nonuniform input against the original prefill bitwise and use the original path on disagreement. This avoids an extra packed weight copy and doesn't assume that every CPU picks the same block size.

With ten available lanes and Chinese text longer than 64 characters, estimate passage size after expanding quantities. Prefer natural stops and back up to a comma outside parentheses or quotes when adding a clause would exceed the target. Keep a short ending with the previous clause. Retry the original splitter before giving up batching if any resulting passage exceeds 64 characters.

## Verification
Run `TTS_TEST_MODEL=/path/to/Qwen3-TTS-12Hz-0.6B-CustomVoice RAYON_NUM_THREADS=16 cargo test --locked --release -p deepseek-code-tts --lib batched_ -- --include-ignored --test-threads=1 --nocapture`. The projection test uses widths 1024, 2048 and 3072 with 1024 output rows. The real-model test matched the original streaming PCM sample for sample for one through eleven short passages (seed 42, eight frames each, up to ten active). It also checked slot reuse, cancellation and a too-small shared frame budget. This is not a claim that two unseeded long requests produce identical speech.

One warmed Release `/api/tts` run per variant on the same four-paragraph input took 143.03 s for the predictor alone (71.92 s audio), then 124.81 s for both transformers (72.48 s audio, RTF 1.72, peak RSS 7.14 GiB). The final recording reached the last sentence with no continuous second below −45 dBFS. A separate disconnect after 3 s of generation was followed by a successful short request in 2.86 s including synthesis. Apple target Candle features were unchanged; M2 timings were not measured.

After the waveform optimization, compare four lanes at `7e9a02d9` against eight lanes with paired query heads. With seed 42, the same 268-character forecast took 66.12 s vs 52.20 s in warmed `Model::synthesize` on the Ryzen. All 1,518,720 F32 samples were bit-identical. This comparison excludes HTTP and WAV encoding.

Compare `be0cf644` to balanced ten-way synthesis on the same input with 16 Rayon threads. At seeds 42 and 17, the number of steps with only one or two active passages fell from 33/38 to 8/6 and total steps from 150/157 to 97/97. Warm synthesis took 52.13/54.19 s before and 48.80/45.72 s after, with slightly longer output both times. Changing the split changes the audio. The seed 42 automatic split matched the manually selected ten passages bit for bit, not the old eight passages. Twelve manual splits saved only 0.82 s over ten in one run.

For two-position prefill, compare the final hidden states and each layer's two cached keys and values across one to ten passages. All 1,239,040 F32 values matched. Against `2258c1aa`, warm synthesis with seeds 42 and 17 took 31.82 → 29.56 s and 32.44 → 30.74 s, with all 3,168,000 samples bit-identical. A separate build with the block depth deliberately changed to 1,024 rejected the fast path at load and matched all 1,574,400 samples for seed 42. This simulated a mismatch; it wasn't a second CPU.
