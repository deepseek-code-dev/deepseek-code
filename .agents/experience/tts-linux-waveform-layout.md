---
name: tts-linux-waveform-layout
description: Linux CPU Qwen3-TTS waveform reconstruction is slow even with time-major maps. Use parallel residual tiles and AVX-512F weight panels, checking GEMM rounding and overlap at tails.
---

## Symptom
After combining four streams of speech-code generation on a Ryzen 7 8745H, the two transformers averaged about 54–61 ms per frame at full occupancy, but reconstructing 100–150 frames of audio still took 72–77 ms per frame in the same process. Overlapping the stages with another thread pool gave only a modest improvement in an exploratory run.

The first time-major implementation still took about 20 ms/frame in isolation, including 11–12 ms for seven-tap convolutions. It agreed with the original decoder at 8/100/150 frames but differed by up to 5.96e-8 near the end at 13/26 frames.

## Cause
Candle 0.11 CPU `conv1d` unfolds the input, multiplies time-major rows and copies the output back to channel-major order. The waveform decoder repeats this at increasing temporal resolutions, up to 1,920 samples per frame. Separate SnakeBeta operations also traverse full-sized intermediate tensors. Splitting input into independent pieces would discard causal context at each boundary.

Unfolding up to 32 MiB at a time still materialized the whole activation, projection and skip tensors in separate passes. At the single-output layer, the old 12,416-row tiles left 128 or 256 samples at 13 or 26 frames. The AVX2 `gemm` 0.19 dispatch for at most 256 outputs uses a different reduction order. Only those tails disagreed.

Residual GEMMs still read the same output-major filters for every time tile. Accumulating over all taps or using fixed blocks of 512 plus a short tail can disagree with `gemm`'s cache-dependent balanced reduction. The last two upsamplers also materialize a full column matrix even though only the current and previous windows contribute to each output.

## Fix
On the Linux x86-64 batched path only, keep vocoder outputs time-major and overlap-add transposed convolution windows with right cropping. Parallelize disjoint time tiles on Rayon, using the same F32 GEMM as Candle with no inner parallelism. Use 32/64/128/128 rows for the residual stages. Index history by full-passage time, explicitly clear padding in reused scratch and preserve channel/tap order. Finish SnakeBeta, pointwise projection and skip addition in the same tile, reusing the unfolded input buffer. At the final mono layer use 384 rows: this divides 1,920 and never triggers the small-output kernel. Leave generation, sample rate and the streaming fallback unchanged.

On AVX-512F, pack 32 output channels together once at load. Compute eight independent rows without reordering products within a depth block. Use `k.div_ceil(k.div_ceil(512))` as the candidate block size, comparing a nonuniform eight-row probe against the actual GEMM bitwise for each matrix. Retain the original GEMM for incompatible kernels or incomplete eight-row groups. For 384→192 and 192→96 upsampling, compute 128 input positions and one preceding position per tile, using the original non-transposed weight strides. Do not add a zero history at internal boundaries.

## Verification
With panels on the same Ryzen, all 24 matrices passed the probe. Run `linux::waveform::tests` with real weights as below, including 128/129/256/257-row overlap checks. All six tests passed and the six decoder outputs still matched bit for bit. Against `504f4cf7`, two warmed rounds with seeds 42 and 17, reversing order on round two, averaged 27.33 → 25.80 s in `Model::synthesize`; all 6,336,000 samples matched. Budget 71.72 MiB of extra packed weights separately from peak RSS.

Compare against `Decoder12Hz::decode` on identical code sequences, not two independent random synthesis requests. In an isolated decoder probe with the pinned 0.6B speech tokenizer and 16 Rayon threads, 8, 100 and 150 frames matched at all 495,360 sample positions. The 100- and 150-frame cases dropped from 49.11/48.55 to 21.83/21.14 ms per frame. These numbers exclude the talker and predictor; measure end-to-end time separately. The in-tree `linux::waveform::tests` include a small-tile dilation test and an opt-in local-weight test crossing the 72-frame attention window.

`TTS_TEST_MODEL=/path/to/Qwen3-TTS-12Hz-0.6B-CustomVoice RAYON_NUM_THREADS=16 cargo test --locked --release -p deepseek-code-tts --lib -- --include-ignored --test-threads=1 --nocapture` passed 27 tests. The fused decoder matched the original bitwise for all 572,160 F32 samples at 1/8/13/26/100/150 frames. Check a partial residual tile, cancellation and invalid matrix sizes without weights. Comparing to `bd86f0fc`, three-run median isolated decode times at 80/100/150 frames fell from 19.95/20.23/20.64 to 11.20/11.64/11.82 ms per frame. With seed 42, one warmed full forecast per version took 48.31 vs 35.95 s in `Model::synthesize`, with all 1,574,400 F32 samples identical. Apple dependency features were unchanged; no M2 timing was taken.
