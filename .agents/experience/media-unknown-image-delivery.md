---
name: media-unknown-image-delivery
description: An ordinary PNG works but PDF pages and video frames disappear with a custom provider and no input list.
---

## Symptom
The model receives the filename or text but cannot see a chart or describe the video. Tests that set an explicit input list can pass on the very same route.

## Cause
Media projection required positive image support, and gated page images on native PDF input. The ordinary PNG path already preserves images unless the model or an explicit image handling setting requires OCR. A provider's lack of a built-in ID does not establish anything about the served model.

## Fix
Use `ocr::policy::image_mode` for derived images too. Decide whether an original PDF can be used separately from whether pages can be sent. Resolve known defaults by model ID and transport without persisting them as user settings. Unlike images, unknown audio is not permission to send audio.

## Verification
`cargo test --locked -p deepseek-code-core --lib -- media::tests::defaults custom_provider_inputs_use_exact_id_and_protocol_unless_overridden` exercises the three-state matrix and actual projection without an input list. For live verification check the first serialized request's image and audio counts, not just the answer: tools can recover the content on later turns.
