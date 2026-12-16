---
name: modelscope-lfs-user-agent
description: ModelScope downloads of ordinary files succeed but the LFS CDN returns HTTP 403 for the same public model when the client does not send a User-Agent.
---

## Symptom
The first local TTS request could download the Qwen3 config files but failed on `merges.txt` after a redirect, returning 503 to the caller.

## Cause
The public model's LFS files are served by a different host. Unlike curl, reqwest does not send a User-Agent by default. That CDN rejected the requests with no User-Agent.

## Fix
Set a descriptive package name/version User-Agent on the reqwest client. Strip the signed redirect URL from errors before logging. Keep the pinned revision and verify the downloaded bytes against the LFS SHA-256 rather than the Git pointer's digest.

## Verification
On the same pinned ModelScope `merges.txt` URL, requests without a User-Agent returned 403 with and without a Referer. With the application User-Agent and a Referer the CDN returned 200 and 1,671,839 bytes, matching the Git LFS size. The rebuilt `dc-server` downloaded the remaining files, returned playable Chinese and English WAVs and reused the cache after restart.
