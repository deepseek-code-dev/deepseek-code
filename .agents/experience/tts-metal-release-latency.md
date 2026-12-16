---
name: tts-metal-release-latency
description: Measure warm dc-server TTS latency on Apple Silicon without confusing model loading or different WAV durations with inference speed.
---

## Symptom
On an Apple M2, a mixed Chinese and English request took about 29 seconds to generate 12.16 seconds of audio even after two earlier requests.

## Cause
The running process was `target/debug/dc-server`. Using Metal does not optimize the Rust host code. The difference between debug and release was much larger than the difference between Metal command buffer settings.

## Fix
Build with `cargo build --locked --release -p deepseek-code-server --bin dc-server` and launch `target/release/dc-server`. For this M2, setting `CANDLE_METAL_COMPUTE_PER_BUFFER=256` on that process gave a small additional improvement over Candle's default of 50. This is not a cross-device default.

## Verification
Warm each process with one short request. Time the entire authenticated `/api/tts` response for the same text and divide by the WAV duration to account for sampling variation. For 12.16 seconds of 24 kHz audio, debug took 28.71 seconds, release took 13.37–13.72 seconds, and release with 256 took 13.00–13.04 seconds. The restarted account-mode server took 13.02 seconds after warm-up. Exclude the first request even if all model files are cached.
