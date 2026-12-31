---
name: TinyASR single-language selection at c2e03f2
description: Use decoder language codes as TinyLID candidates before constructing a session or transcription.
---

## Symptom
Passing a list of languages to the decoder no longer works with the local Apache-2.0 source.

## Cause
The upstream manifest and the registry release both say 0.1.0 but have different APIs and licenses. At c2e03f2 `Session::new` and `Transcription::new` require exactly one language. A base code can select the first writing system for that language.

## Fix
Use the path dependency in `crates/tinyasr`. For auto mode call `lid::Model::detect` with `zh-Hans` and `en` after VAD segmentation. For fixed Chinese map `zh` to `zh-Hans`. Check `Models::langs()` and pass just the selected code to the decoder.

## Verification
With the pinned weights and FLEURS fixtures in `docs/local-asr.md`, `mixed_turns_are_timed_and_inline_words_are_reported` passed with explicit Chinese and English and with automatic switching after a pause. `simultaneous_speakers_share_models_not_state` passed for the streaming path.
