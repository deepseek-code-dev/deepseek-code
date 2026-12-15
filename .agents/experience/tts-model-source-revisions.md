---
name: tts-model-source-revisions
description: Qwen3-TTS can reuse one verified cache across Hugging Face and ModelScope, but the two repositories need separate pinned Git revisions.
---

## Symptom
Requesting `config.json` from Hugging Face with the ModelScope revision for `Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice` returned HTTP 404 even though both hosts publish the model.

## Cause
Git commit IDs identify repository history, not the individual model files. Matching weights do not imply a shared revision. ModelScope also uses a `/models` URL prefix that Hugging Face does not use.

## Fix
Pair each host's URL prefix with its own commit in `crates/tts/src/model.rs`. Share the cache and file manifest only after comparing file sizes and SHA-256 digests. For weights, compare the LFS `sha256` field, not `blobId` or the pointer file hash.

## Verification
Hugging Face returned 404 for `config.json` at the ModelScope revision `70b274883e68023af521a9199603192d58ccdd3f` and 200 at `85e237c12c027371202489a0ec509ded67b5e4b5`. Both hosts' four small files matched the checked-in sizes and SHA-256s. Both weights returned HTTP 206 for bytes 0–15 on each host, and the [Hugging Face LFS metadata](https://huggingface.co/api/models/Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice?blobs=true) matched both expected sizes and SHA-256s.

With an empty TTS cache, an isolated Linux `dc-server` downloaded all six files from Hugging Face. An independent SHA-256 check of the full files, including both weights, matched the manifest. The same `/api/tts` request returned HTTP 200 with non-silent 24 kHz mono PCM WAV audio.
