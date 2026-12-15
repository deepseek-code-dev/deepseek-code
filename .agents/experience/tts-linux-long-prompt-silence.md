---
name: tts-linux-long-prompt-silence
description: Linux Qwen3-TTS can return HTTP 200 and a full 2,048 frames but stop speaking early on a long Chinese forecast with numeric ranges.
---

## Symptom
For a 268-character, four-paragraph weather forecast, warm Release `/api/tts` returned a 163.84 s WAV. Speech stopped in paragraph two. From 25.1 s through the end the signal stayed below −45 dBFS.

## Cause
The model repeated part of the forecast and continued generating silent frames until the 2,048-frame limit. A successful HTTP response and nonempty PCM alone did not detect this. The run did not isolate any single symbol as the trigger. Even after splitting, one eight-way run had a different failure: 7.2 seconds of quiet after the wind speeds, followed by normal speech. Do not stop generation at the first stretch of silence.

## Fix
On Linux, restart Chinese synthesis at natural pauses, expand compact temperatures and ranges into spoken units, and share the original frame budget across passages. Keep the Apple Silicon path separate.

For multi-passage Linux x86-64 batch output only, shorten interior runs of at least 25 complete 80 ms frames with every sample below 0.001 in magnitude. Retain five frames at each edge. Do not touch leading or trailing silence. This postprocessing cannot rescue missed speech or reduce the cost of generating the frames.

## Verification
After a short warm-up, time the same full input, inspect RMS in 100 ms windows and listen through the last sentence. With both this fix and the Linux CPU thread setting, the Ryzen 7 8745H run took 345.03 s instead of 1,749.40 s. The 72.64 s WAV covered all four paragraphs, including the negative temperatures, humidity range and final driving advice. The longest pause below −45 dBFS was 1.0 s. This is an end-to-end comparison, not a fixed-frame throughput measurement.

Replaying eight saved PCM16 recordings through `shorten_silent_gaps` changed only the 80.24 s recording. It removed 24.00–30.24 s (maximum absolute PCM16 value 16), leaving a 74.00 s recording with all retained samples unchanged. The original failed sample with trailing silence was unchanged. Inspect the join by ear and use `only_shortens_long_interior_silence` for multiple gaps, threshold and edge cases.
