---
name: linux-cua-verified-editabletext
description: Distinguish an invalid AT-SPI destination from a correctly targeted editable control that has no EditableText interface.
---

## Symptom

`setValue(index, value)` fails even though the entry can receive focus and AT-SPI reports it as editable. An error constructing an EditableText proxy is not evidence that the target lacks the interface.

## Cause

The Linux setter and reader split the cached sender/path at the first colon, losing the unique D-Bus sender. Separately, editable state and the Text or Action interfaces do not supply a directed text setter. A failed character-count read interpreted as zero could also falsely verify an empty string.

## Fix

Use the indexed click path's validated address and live window/element identity for both operations. Check state and advertised interfaces, send one `EditableText.SetTextContents`, and verify with `Text.GetText(0, -1)`. Do not turn read errors into empty text, expose either value in errors, or resend an unacknowledged write. Reject unsupported and protected controls without alternative input.

## Verification

Use a private GTK entry and a synthetic editable-state Text/Action-only accessible. Count method calls without their bodies, check independent text equality and activation count, and keep a separate-process decoy unchanged. Test a clear followed by failed read-back and an applied edit with delayed acknowledgement. These test Linux AT-SPI contracts, not a particular Electron application.
