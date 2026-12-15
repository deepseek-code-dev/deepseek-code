---
name: tts-linux-long-prompt-silence
description: Linux Qwen3-TTS can return HTTP 200 and a full 2,048 frames but stop speaking early on a long Chinese forecast with numeric ranges.
---

## Symptom
For a 268-character, four-paragraph weather forecast, warm Release `/api/tts` returned a 163.84 s WAV. Speech stopped in paragraph two. From 25.1 s through the end the signal stayed below −45 dBFS.

## Cause
The model repeated part of the forecast and continued generating silent frames until the 2,048-frame limit. A successful HTTP response and nonempty PCM alone did not detect this. The run did not isolate any single symbol as the trigger.

## Fix
On Linux, restart Chinese synthesis at natural pauses, expand compact temperatures and ranges into spoken units, and share the original frame budget across passages. Keep the Apple Silicon path separate.

## Verification
After a short warm-up, time the same full input, inspect RMS in 100 ms windows and listen through the last sentence. With both this fix and the Linux CPU thread setting, the Ryzen 7 8745H run took 345.03 s instead of 1,749.40 s. The 72.64 s WAV covered all four paragraphs, including the negative temperatures, humidity range and final driving advice. The longest pause below −45 dBFS was 1.0 s. This is an end-to-end comparison, not a fixed-frame throughput measurement.
