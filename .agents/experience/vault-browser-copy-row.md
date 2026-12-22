---
name: vault-browser-copy-row
description: Browser saveToVault rejects a direct numeric text node next to a copy button even when the selector is unique.
---

## Symptom

A visible numeric identifier and its copy button share one element. The numeric text has no element of its own for a CSS selector.

## Cause

The plain-element path rejects all element children. Reading the parent's innerText instead can join the button label or other values into the credential.

## Fix

In `crates/runtime/src/tools/browser/save.js`, require exactly one nonblank direct text node of ASCII digits and one copy control. The target console uses a sibling `div.dtd-typography-copy`, not a native button. Permit an unlabelled decorative icon only on this specific DIV; otherwise require Copy or 复制. Check visibility, layout, masking and editability; preserve the digits as a string and use the existing encrypted return path. Never click the control or read the clipboard.

## Verification

`node --test crates/runtime/src/tools/browser/save.test.mjs` passed both tests, including decrypting synthetic values with leading zeros. In a fresh dsb tab at a temporary loopback origin, the fixed script returned only encrypted fields for three layouts and refused eleven ambiguous, hidden, masked or editable variants. This checks the browser script, not the Rust HTTPS gate or a live Vault.

The additional dsb DOM run for `div.dtd-typography-copy` accepted an SVG icon and both labels, and refused six cases: numeric label, hidden numeric text, input, second value, lookalike class and hidden control.
