---
name: read-malformed-image
description: Read reports success for a truncated PNG and the provider rejects the entire following request.
---

**Symptom:** The tool continuation fails with HTTP 400 even though Read called the file an image.

**Cause:** Read used the byte signature to identify the MIME type but never decoded the file. The tool loop published and saved the returned bytes as image content.

**Fix:** Validate the captured bytes before returning an image. Bound file size and decoded pixel count; for PNG, decode rows and consume through IEND. Return a tool error without an attachment on failure. This prevents new bad Read results, not previously stored ones.

**Verification:** `scripts/test-read-image.py` reproduced a 400 on the second local Responses request with a 12-byte PNG. The fixed release sent only the valid image, kept the invalid-image error and the text result paired with their calls, and resumed the synthetic session on Responses, Chat Completions and Anthropic Messages.
