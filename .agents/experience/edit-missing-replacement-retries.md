---
name: edit-missing-replacement-retries
description: Edit repeatedly calls the same missing new_string even after receiving tool errors.
---

## Symptom
The provider returned identical Edit arguments without new_string despite receiving the previous failures. No text was replaced.

## Cause
Only file_path was required at the schema root. Edit was outside the turn retry guard, and a text mismatch returned Ok with success:false rather than Err.

## Fix
Require either a single replacement pair or a nonempty edits array of pairs. Never infer deletion from an absent field. Validate before I/O and count identical Edit errors for the same input and workspace, including structured failures. Warn on the second and block unchanged execution from the third.

## Verification
`cargo test --locked -p deepseek-code-runtime --lib -- tool_loop::recovery:: tools::directory_edit_regressions::edit_` covers validation, explicit deletion and error identity. `cargo test --locked -p deepseek-code-cli --test tools_cli repeated_incomplete_edit` uses a local model fixture and verifies the corrected replacement in the file after the blocked attempt.
