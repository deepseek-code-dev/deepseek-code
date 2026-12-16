---
name: macos-cua-unfocused-textarea
description: macOS cua_js setValue on an editable but unfocused DCD WebKit AXTextArea reports a read-back mismatch and leaves Send disabled.
---

## Symptom

In a new Work chat and after pressing Tab in an existing chat, `setValue` failed verification with an empty observed value. The draft stayed empty. The same text worked when the editor was focused.

## Cause

WebKit reported a settable `AXValue` and accepted the setter on the unfocused multi-line editor, but did not retain the text. The delayed read-back correctly detected the mismatch.

## Fix

After checking the live enabled state and writable value, request `AXFocused` on the same unfocused `AXTextArea` before the single `AXValue` write. Do not synthesize a click or keyboard input, replay a write, or suppress read-back failures. On macOS with `via_helper`, the installed Helper runs this code, not the client CLI.

## Verification

`cargo test --locked -p deepseek-code-computer-use` passed 37 tests, including the focus guard and mismatch verification. After a same-identity signed Helper upgrade, use the same DCD window and unfocused empty editor. A direct Chinese `setValue` persisted, enabled Send and focused that field. Clearing the focused draft disabled Send. After Tab, direct writes worked again in chat and reading mode without a preceding click. The test queries were submitted only by separate explicit Send actions.
