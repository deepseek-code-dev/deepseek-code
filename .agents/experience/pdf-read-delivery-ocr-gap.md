---
name: pdf-read-delivery-ocr-gap
description: A model gets a scanned page image and a conflicting partial Read result about a missing OCR package.
---

## Symptom
The model sees both a page image and a missing OCR warning, even though the page was delivered.

## Cause
Read extracts text before the transport knows which PDF pages it will send. The text preview used to expose the unavailable-package metadata and the page failure block unconditionally.

## Fix
Retain the raw diagnostics. Store the affected page numbers with the media reference and defer the model-facing warning to projection. Remove a page from the gap list only when its image fits; a delivered original covers the selected pages too.

## Verification
`cargo test --locked -p deepseek-code-core --lib -- scanned_read_reports media_read_scan` checks the same result as text, page images and a native PDF, with and without model preview formatting. On Unix install `pdftoppm` to exercise the image path.
