---
name: tts-linux-sampling-range
description: On Linux x86-64, Qwen3-TTS batches with no seed can take many more steps than seeded runs because TaleChime 0.4.1 samples only the bottom of the cumulative probability range.
---

## Symptom
The same ten passages of a Chinese forecast finished in 97 steps with either fixed seed, but took 129–160 steps without a seed. One passage kept the whole weight scan running well after most others had finished. Measuring only fixed seeds hid the difference.

## Cause
In `talechime-qwen3-tts` 0.4.1, `SamplingContext::new(None)` multiplies the subsecond nanosecond count plus a counter by 1,103,515,245, adds 12,345 and divides by `u64::MAX`. Over 2,048 draws this stays below 0.06. `multinomial_sample` walks the filtered probabilities in vocabulary order, not in decreasing probability order. The bias is toward earlier vocabulary IDs, not necessarily the most likely tokens.

## Fix
For multi-passage Linux x86-64 batches, use an independent OS-generated seed per passage to select the library's PCG path. Generate a fresh seed on a streaming restart unless the caller specified one. Preserve explicit seeds (including zero), single-passage handling and the Apple implementation. Recheck the library's sampler on upgrades.

## Verification
Pass a CPU F32 zero tensor of shape `[2048, 100]` to `generation::sample` with temperature 1, top-k 0 and top-p 1. In one probe no unseeded token reached ID 6; seed 42 and an OS seed both spanned 0–99, with 993 and 1,019 IDs at least 50. Check `seeds_only_implicit_multi_passage_sampling` and the real-weight `batched_predictor_matches_streaming_pcm` separately.

Three warmed `Model::synthesize` trials before and after the change took 51.66–59.55 s vs 43.08–45.71 s. Steps fell to 91–101. No trial restarted a passage or trimmed a gap. The generated audio changed in length too; this is not a kernel speedup or proof of the cause of any individual slow HTTP response.
