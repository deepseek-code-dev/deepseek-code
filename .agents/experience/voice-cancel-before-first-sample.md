---
name: voice-cancel-before-first-sample
description: Ctrl+C immediately after the recording prompt reports Microphone returned no audio instead of cancelling.
---

## Symptom

`dcl voice --push-to-talk` exits with an audio error if interrupted before the first capture callback.

## Cause

The input reader returns `None` on interruption. The CLI awaited `Recording::finish()` before checking that result, so a zero-sample error took precedence over cancellation.

## Fix

Check for confirmation before consuming the capture result. Dropping the recording stops and joins its thread. An explicit Enter still reports an invalid recording.

## Verification

`voice::tests::cancelling_before_first_sample_stops_recording_without_an_audio_error` covers cancellation and confirmation with the same empty audio result. In an isolated Linux PTY with a PulseAudio null-sink monitor, immediate Ctrl+C exited successfully without transcription. The next push-to-talk capture and two consecutive recordings transcribed Chinese and English offline.
