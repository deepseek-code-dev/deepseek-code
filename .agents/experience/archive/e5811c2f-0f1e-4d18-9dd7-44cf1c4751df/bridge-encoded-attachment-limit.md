---
name: bridge-encoded-attachment-limit
description: Desktop media can fit the file limit but exceed the Bridge JSON extractor's default body limit.
---

**Symptom:** Small attachments work, but an attachment of about 1.5 MiB or more can get HTTP 413 before chat or queue admission. A mock that only inspects the React request will miss this.

**Cause:** Inline base64 takes `4 * ceil(bytes / 3)` bytes before the JSON envelope. Axum's default 2 MiB body limit applies before `normalize_user_content` checks the 32 MiB block array. An Axum mock provider can independently hit the same limit on the outgoing request.

**Fix:** Set a bounded `DefaultBodyLimit` on the chat and queue input routes, allowing space for the envelope. Keep the per-file and message checks. Give the local provider fixture enough room to inspect the encoded request without changing other routes.

**Verification:** Run `cargo test --locked -p deepseek-code-desktop --test conversation_images_bridge`. The real Bridge receives a 1,700,000-byte WAV fixture named `sound.bin`. Check that Chat Completions receives the exact bytes as audio while saved history and the paused queue return the same `media_ref` without inline data.
