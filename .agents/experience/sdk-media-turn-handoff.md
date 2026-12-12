---
name: sdk-media-turn-handoff
description: A stream-json frame is normalized correctly but its non-image attachments disappear from the provider request.
---

**Symptom:** The same PDF, audio or video reaches the provider with an `@file` mention but a stream-json message containing the file sends only the caption. The CLI still reports success.

**Cause:** `sdk_input::parse_line` retains normalized blocks and separately constructs text. `sdk::run_inner` used only `image_url` to decide whether to pass those blocks to `session.sdk_content`. Other attachments silently took the text-only path before provider projection.

**Fix:** Keep the complete ordered content whenever a normalized block is not text. Use that same decision for local command parsing and alias expansion. Keep the original envelope for SDK message replay.

**Verification:** With a local HTTP mock and a real `dcl --print --input-format stream-json`, the PDF request changed from zero images to two. WAV produced one audio part and mixed MP4 produced eight images and one audio part. After deleting each source and resuming with a text-only model, all three requests contained text instead of binary parts. `stream_json_keeps_non_image_media_and_its_caption_on_replay` covers the undeclared-audio case across two turns.
