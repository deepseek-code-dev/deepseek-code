---
name: tts-linux-waveform-layout
description: Linux CPU Qwen3-TTS waveform reconstruction can take longer than batched code generation. Keep vocoder matrices time-major and tile the seven-tap convolutions without losing history.
---

## Symptom
After combining four streams of speech-code generation on a Ryzen 7 8745H, the two transformers averaged about 54–61 ms per frame at full occupancy, but reconstructing 100–150 frames of audio still took 72–77 ms per frame in the same process. Overlapping the stages with another thread pool gave only a modest improvement in an exploratory run.

## Cause
Candle 0.11 CPU `conv1d` unfolds the input, multiplies time-major rows and copies the output back to channel-major order. The waveform decoder repeats this at increasing temporal resolutions, up to 1,920 samples per frame. Separate SnakeBeta operations also traverse full-sized intermediate tensors. Splitting input into independent pieces would discard causal context at each boundary.

## Fix
On the Linux x86-64 batched path only, keep vocoder outputs time-major, fuse the elementwise SnakeBeta calculation and overlap-add transposed convolution windows with right cropping. For each seven-tap convolution use at most 32 MiB of unfolded data per tile, index the original input using full-passage time and preserve channel/tap order for F32 accumulation. Leave generation, sample rate, and the streaming fallback unchanged.

## Verification
Compare against `Decoder12Hz::decode` on identical code sequences, not two independent random synthesis requests. In an isolated decoder probe with the pinned 0.6B speech tokenizer and 16 Rayon threads, 8, 100 and 150 frames matched at all 495,360 sample positions. The 100- and 150-frame cases dropped from 49.11/48.55 to 21.83/21.14 ms per frame. These numbers exclude the talker and predictor; measure end-to-end time separately. The in-tree `linux::waveform::tests` include a small-tile dilation test and an opt-in local-weight test crossing the 72-frame attention window.

`TTS_TEST_MODEL=/path/to/Qwen3-TTS-12Hz-0.6B-CustomVoice RAYON_NUM_THREADS=16 cargo test --locked --release -p deepseek-code-tts --lib -- --include-ignored --test-threads=1 --nocapture` passed all 20 tests, including the 1/8/100/150-frame decoder comparison and the seeded short-passage streaming comparison. The same warmed four-paragraph Release request took 77.63 s for 73.36 s of audio (RTF 1.058, peak RSS 6.03 GiB), versus 124.81 s for 72.48 s before this change. Listening confirmed the ending, not perfect pronunciation. Apple dependency features were unchanged; no M2 timing was taken.
