---
name: vault-browser-save-result
description: A token returned by a dsb script can appear in the Browser result even when sensitive diagnostics and final page state are disabled.
---

## Symptom

A script that reads a newly issued token for storage would still pass its return value through dsb, even if logs and the final page snapshot were suppressed. Rendering the ordinary Browser result could also write it to the output cache.

## Cause

dsb treats the script result as requested data, not a diagnostic. Masking an existing Vault reference cannot mask a value that has never been saved.

## Fix

For `browserUse.saveToVault()` use a fixed script on the active bound loopback task. Check the exact HTTPS origin and a unique visible token element in the same evaluation. Encrypt in the page for a fresh host key, then authenticate the ciphertext and insert a new field in the foreground Vault. Never route a raw reply or error through the normal renderer. This protects the transfer, not the page itself; verify issuance separately without reading the value.

## Verification

On macOS the bound dsb page passed an ephemeral WebCrypto round trip with a generated fixture and rejected password and hidden inputs. An offline DOM fixture running `crates/core/src/tools/browser/save.js` rejected a mismatched origin, a frame, zero or multiple matches, a password input, an editable input, a hidden input, blank text and oversized text. The first seven failures occurred before reading the value.

`verify_vault_shared.py target/debug/dcl` in the sibling dev-support Vault fixtures exercised the fixed script with Node WebCrypto and a mock dsb. A separate foreground terminal reused the saved reference. Deliberately echoed values did not appear in the model requests, captured terminal output or inspected files. `tools::browser::tests::vault_save_requires_bound_page_and_authenticated_ciphertext` also rejected a modified ciphertext and duplicate insertion without creating an output cache.
