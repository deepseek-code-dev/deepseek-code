---
name: tts-linux-shared-weights
description: Speed up long Linux CPU Qwen3-TTS requests by running independent passages over shared F32 tensors without sharing a non-Sync model.
---

## Symptom
Even after making the Rayon thread count explicit, a warm Release request for four paragraphs took 345.03 s to produce 72.64 s of speech on a Ryzen 7 8745H.

## Cause
Single-token projections spend much of generation in the serial matrix-vector path of `gemm`. More Rayon threads alone do not parallelize that path. `Qwen3TTS` is not `Sync`, and loading separate model instances directly from the checkpoint repeats the CPU conversion of the large BF16 weights.

## Fix
On Linux CPU, convert the pinned model's weights to F32 once and give each worker its own `Qwen3TTS::from_weights` instance backed by the shared Candle tensors. Preset voices only need decoder weights from the speech tokenizer. Use at most four workers on one Rayon pool, keep output slots in input order, and share cancellation and the frame budget across all passages. Leave the Metal path alone.

## Verification
With seed 42 and 16 codec frames per stream, one, two, three, four and six concurrent streams averaged 368, 294, 273, 254 and 246 ms per frame respectively (wall time divided by total frames). All PCM hashes matched the original loader. Four streams captured most of the gain. Run `TTS_TEST_MODEL=/path/to/Qwen3-TTS-12Hz-0.6B-CustomVoice RAYON_NUM_THREADS=16 cargo test --locked --release -p deepseek-code-tts --lib shared_weights_match_serial_pcm -- --ignored` to compare four distinct short prompts sample by sample with the serial loader.

On the same Ryzen, after warming `target/release/dc-server` with a short request, the 268-character Wuhan forecast took 227.86 s for 71.28 s of audio (3.20 s per second of audio, previously 4.75). Peak server RSS was 7.05 GiB. The four paragraphs played in order through the final advice, with no pause longer than 1.0 s below −45 dBFS. The model still mispronounced 行 in 出行. In a separate run, disconnecting three seconds into the long request and immediately requesting 你好。 returned a valid short WAV in 4.92 s. These Linux timings do not measure Metal performance.
