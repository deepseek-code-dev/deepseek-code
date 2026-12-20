---
name: tts-linux-projection-register-spills
description: A Linux x86-64 Qwen3-TTS projection can pass sample checks but regress from 32 to 47 seconds if LLVM spills the nine- or ten-way accumulators.
---

## Symptom
On a Ryzen 7 8745H, the ten-passage predictor benchmark improved with 32-element half blocks, but a cleaned-up implementation took 47.10 and 47.52 s to synthesize the forecast with seeds 42 and 17. A single-passage warmup still took about 2.5 s. All outputs matched the reference bit for bit.

## Cause
Each passage needs four 16-lane sums to match the 64-element AVX2 reduction. Nine or ten passages exceed the 32 available vector registers. Computing half a block at a time reduces the live set, but with rustc 1.99.1 the loop over `[0, 32]` still generated stack-based fused multiply-adds and scalar code in the ten-passage kernel. The benchmark had used a bounded integer range instead.

## Fix
In `linux/projection.rs::project_wide` keep `for part in 0..2` with `let start = part * 32` and 32-element local accumulators for nine passages. For ten, split the passages instead: two groups of five with 64 elements each still need only 20 live vector sums. Each group reads the same weight row but consumes complete input tiles. Keep the final F32 reduction unchanged, and dispatch only for nine or ten active passages on AVX-512F hardware. Do not infer equivalent code generation from mathematically equivalent loops.

## Verification
Use `nm -S -C` to locate both BF16 `project_wide` instantiations, then `objdump -d` with their start and stop addresses. The fixed standalone binary had 36 and 40 ZMM fused multiply-add instructions respectively, none addressing the stack. On 16 Rayon threads, warm each process separately and alternate the order of old and new builds. Synthesis against `2f7d76ac` took 36.30 → 31.75 s for seed 42 and 36.67 → 31.87 s for seed 17. All 3,168,000 F32 samples matched. Recheck the actual Release binary when changing compiler, profile or loop shape. The exact instruction count is not a portable test assertion.

With the later fixed-history predictor, alternating two rounds per seed at 16 threads reduced mean synthesis from 25.3906 s (10 × 32) to 25.0278 s (5 × 64), with all 6,336,000 paired F32 samples identical. Check `wide_and_avx2_kernels_match_for_nine_and_ten_passages` for the reduction itself. The separate 23.82 s result required both eight distinct physical cores and ten simultaneous passages in an experimental harness. Reducing the thread count alone does not reproduce it.
